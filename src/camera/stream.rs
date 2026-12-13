//! A native WebRTC receiver for the LR5 Pro. Each remote track exposes its
//! negotiated codec, SSRC and async RTP packet reader.
use super::{CameraClient, CameraSession, CameraSignalingRelay, RelayEvent};
use crate::{Error, Result};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time,
};
use webrtc::{
    api::{
        APIBuilder, interceptor_registry::register_default_interceptors, media_engine::MediaEngine,
        setting_engine::SettingEngine,
    },
    ice_transport::{ice_candidate::RTCIceCandidateInit, ice_server::RTCIceServer},
    interceptor::registry::Registry,
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        peer_connection_state::RTCPeerConnectionState,
        sdp::session_description::RTCSessionDescription,
    },
    rtp_transceiver::{
        RTCRtpTransceiverInit, rtp_codec::RTPCodecType,
        rtp_transceiver_direction::RTCRtpTransceiverDirection,
    },
    track::track_remote::TrackRemote,
};

fn rtc_error(_: webrtc::Error) -> Error {
    Error::Protocol("Camera WebRTC negotiation or transport failed".into())
}

fn ice_servers(session: &CameraSession) -> Vec<RTCIceServer> {
    let mut servers = Vec::<RTCIceServer>::new();
    for cred in &session.turn_servers {
        let urls = ["turnUrl", "urls", "uris"]
            .iter()
            .find_map(|key| match &cred[*key] {
                Value::String(url) if !url.is_empty() => Some(vec![url.clone()]),
                Value::Array(urls) if !urls.is_empty() => Some(
                    urls.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect(),
                ),
                _ => None,
            })
            .unwrap_or_default();
        if !urls.is_empty() {
            servers.push(RTCIceServer {
                urls,
                username: cred["username"].as_str().unwrap_or_default().into(),
                credential: cred["password"]
                    .as_str()
                    .or_else(|| cred["credential"].as_str())
                    .unwrap_or_default()
                    .into(),
            });
        }
        if let Some(stun) = cred["stunUrl"].as_str().filter(|s| !s.is_empty())
            && !servers.iter().any(|s| s.urls.iter().any(|u| u == stun))
        {
            servers.push(RTCIceServer {
                urls: vec![stun.into()],
                ..Default::default()
            });
        }
    }
    servers
}

async fn new_peer(
    settings: SettingEngine,
    ice_servers: Vec<RTCIceServer>,
) -> Result<Arc<RTCPeerConnection>> {
    let mut media = MediaEngine::default();
    media.register_default_codecs().map_err(rtc_error)?;
    let registry = register_default_interceptors(Registry::new(), &mut media).map_err(rtc_error)?;
    let api = APIBuilder::new()
        .with_setting_engine(settings)
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .build();
    let config = RTCConfiguration {
        ice_servers,
        ..Default::default()
    };
    Ok(Arc::new(
        api.new_peer_connection(config).await.map_err(rtc_error)?,
    ))
}

/// A negotiated camera stream. Read audio and video tracks with `next_track`.
///
/// ```no_run
/// use litterbot::{Result, camera::{CameraClient, CameraStream, DecodedTrack, MediaFrame}};
///
/// async fn read_frame(camera: &CameraClient) -> Result<()> {
///     let mut stream = CameraStream::start(camera).await?;
///     if let Some(track) = stream.next_track().await {
///         let mut decoded = DecodedTrack::new(track)?;
///         match decoded.next_frame().await? {
///             MediaFrame::Video { width, height, .. } => println!("{width} × {height} pixels"),
///             MediaFrame::Audio { sample_rate, .. } => println!("{sample_rate} Hz"),
///         }
///     }
///     stream.stop().await
/// }
/// ```
pub struct CameraStream {
    pub session: CameraSession,
    peer: Option<Arc<RTCPeerConnection>>,
    tracks: mpsc::Receiver<Arc<TrackRemote>>,
    state: watch::Receiver<RTCPeerConnectionState>,
    signaling: Option<JoinHandle<()>>,
}

impl CameraStream {
    /// Starts receiving on a fresh session. An unanswered offer gets one retry
    /// with a new peer and credentials.
    pub async fn start(client: &CameraClient) -> Result<Self> {
        for _ in 0..2 {
            let session = client.generate_session(true).await?;
            let peer = new_peer(SettingEngine::default(), ice_servers(&session)).await?;
            let mut stream = Self::attach(session, peer);
            match stream.negotiate().await {
                Ok(true) => return Ok(stream),
                Ok(false) => stream.stop().await?,
                Err(err) => {
                    let _ = stream.stop().await;
                    return Err(err);
                }
            }
        }
        Err(Error::Protocol(
            "Camera did not answer after two offers".into(),
        ))
    }

    fn attach(session: CameraSession, peer: Arc<RTCPeerConnection>) -> Self {
        let (track_tx, tracks) = mpsc::channel(4);
        peer.on_track(Box::new(move |track, receiver, _| {
            let tx = track_tx.clone();
            Box::pin(async move {
                // PT 0 (PCMU) also initializes TrackRemote's payload type, so
                // webrtc-rs can skip filling the codec on the first packet.
                if track.codec().capability.mime_type.is_empty()
                    && let Some(codec) = receiver
                        .get_parameters()
                        .await
                        .codecs
                        .into_iter()
                        .find(|codec| codec.payload_type == track.payload_type())
                {
                    track.set_codec(codec);
                }
                let _ = tx.send(track).await;
            })
        }));
        let (state_tx, state) = watch::channel(RTCPeerConnectionState::New);
        peer.on_peer_connection_state_change(Box::new(move |value| {
            state_tx.send_replace(value);
            Box::pin(async {})
        }));
        Self {
            peer: Some(peer),
            session,
            tracks,
            state,
            signaling: None,
        }
    }

    async fn negotiate(&mut self) -> Result<bool> {
        let pc = self.peer.as_ref().expect("live peer");
        for kind in [RTPCodecType::Video, RTPCodecType::Audio] {
            let init = RTCRtpTransceiverInit {
                direction: RTCRtpTransceiverDirection::Recvonly,
                send_encodings: vec![],
            };
            let transceiver = pc
                .add_transceiver_from_kind(kind, Some(init))
                .await
                .map_err(rtc_error)?;
            let available = transceiver.receiver().await.get_parameters().await;
            let codecs = available
                .codecs
                .into_iter()
                .filter(|c| {
                    matches!(
                        c.capability.mime_type.to_ascii_lowercase().as_str(),
                        "video/h264" | "audio/opus" | "audio/pcma" | "audio/pcmu"
                    )
                })
                .collect();
            transceiver
                .set_codec_preferences(codecs)
                .await
                .map_err(rtc_error)?;
        }
        let offer = pc.create_offer(None).await.map_err(rtc_error)?;
        let mut gathered = pc.gathering_complete_promise().await;
        pc.set_local_description(offer).await.map_err(rtc_error)?;
        time::timeout(Duration::from_secs(20), gathered.recv())
            .await
            .map_err(|_| Error::Protocol("Camera ICE gathering timed out".into()))?;
        let local = pc
            .local_description()
            .await
            .ok_or_else(|| Error::Protocol("Camera offer missing".into()))?;
        let mut relay = CameraSignalingRelay::new();
        let Some(answer) = relay.start_with_session(&self.session, &local.sdp).await? else {
            return Ok(false);
        };
        pc.set_remote_description(RTCSessionDescription::answer(answer).map_err(rtc_error)?)
            .await
            .map_err(rtc_error)?;
        let peer = Arc::clone(pc);
        self.signaling = Some(tokio::spawn(async move {
            while let Some(RelayEvent::Candidate(c)) = relay.next_event().await {
                // A malformed candidate should not discard subsequent candidates.
                let _ = peer
                    .add_ice_candidate(RTCIceCandidateInit {
                        candidate: c.candidate,
                        sdp_mid: Some(c.sdp_mid),
                        sdp_mline_index: Some(c.sdp_m_line_index),
                        username_fragment: None,
                    })
                    .await;
            }
        }));
        Ok(true)
    }

    pub fn connection_state(&self) -> watch::Receiver<RTCPeerConnectionState> {
        self.state.clone()
    }

    pub async fn wait_for_connection(&self, timeout: Duration) -> bool {
        let mut states = self.connection_state();
        let waiting = async {
            loop {
                match *states.borrow_and_update() {
                    RTCPeerConnectionState::Connected => return true,
                    RTCPeerConnectionState::Closed | RTCPeerConnectionState::Failed => {
                        return false;
                    }
                    _ => {}
                }
                if states.changed().await.is_err() {
                    return false;
                }
            }
        };
        time::timeout(timeout, waiting).await.unwrap_or(false)
    }

    /// Returns an audio or video track. Use `track.kind()`, `track.codec()` and
    /// `track.read_rtp().await` to route or consume encoded media.
    pub async fn next_track(&mut self) -> Option<Arc<TrackRemote>> {
        // A failed peer may still own the channel sender through its callback.
        loop {
            if self.peer.is_none()
                || matches!(
                    *self.state.borrow_and_update(),
                    RTCPeerConnectionState::Closed | RTCPeerConnectionState::Failed
                )
            {
                return None;
            }
            tokio::select! {
                result = self.tracks.recv() => return result,
                state = self.state.changed() => if state.is_err() { return None; }
            }
        }
    }

    pub async fn stop(&mut self) -> Result<()> {
        self.tracks.close();
        if let Some(task) = self.signaling.take() {
            task.abort();
            let _ = task.await;
        }
        if let Some(peer) = &self.peer {
            peer.close().await.map_err(rtc_error)?;
        }
        self.peer = None;
        Ok(())
    }
}

impl Drop for CameraStream {
    fn drop(&mut self) {
        if let Some(task) = self.signaling.take() {
            task.abort();
        }
        if let Some(peer) = self.peer.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                let _ = peer.close().await;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_turn_aliases_without_external_stun_fallback() {
        let session = CameraSession::from_response(
            json!({"turnCredentials":{"turnUrl":"turn:coturn.watford-prod.ienso-dev.com:443?transport=tcp",
            "stunUrl":"stun:coturn.watford-prod.ienso-dev.com:3478","username":"u","password":"p"}}),
        );
        let servers = ice_servers(&session);
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0].credential, "p");
        assert_eq!(
            servers[1].urls,
            ["stun:coturn.watford-prod.ienso-dev.com:3478"]
        );
        assert!(ice_servers(&CameraSession::from_response(json!({}))).is_empty());
    }

    // Both peers use loopback ICE candidates and no external STUN service.
    #[tokio::test]
    async fn receives_and_decodes_audio_from_a_local_webrtc_peer() {
        use crate::camera::{DecodedTrack, MediaFrame};
        use base64::{Engine, engine::general_purpose::STANDARD};
        use futures_util::{SinkExt, StreamExt};
        use tokio::{net::TcpListener, sync::oneshot};
        use tokio_tungstenite::{accept_async, tungstenite::Message};
        use webrtc::{
            ice::network_type::NetworkType, media::Sample,
            rtp_transceiver::rtp_codec::RTCRtpCodecCapability,
            track::track_local::track_local_static_sample::TrackLocalStaticSample,
        };

        fn loopback() -> SettingEngine {
            let mut settings = SettingEngine::default();
            settings.set_include_loopback_candidate(true);
            settings.set_network_types(vec![NetworkType::Udp4]);
            settings.set_ip_filter(Box::new(|ip| ip.is_loopback()));
            settings
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let session = CameraSession::local_test_session(listener.local_addr().unwrap());
        let (done_tx, mut done) = oneshot::channel::<()>();
        let device = tokio::spawn(async move {
            let mut ws = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            let wire: Value =
                serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            let offer =
                String::from_utf8(STANDARD.decode(wire["sdp"].as_str().unwrap()).unwrap()).unwrap();
            assert!(offer.contains("a=recvonly") && offer.contains("H264/90000"));
            let remote = new_peer(loopback(), vec![]).await.unwrap();
            let codec = RTCRtpCodecCapability {
                mime_type: "audio/PCMU".into(),
                clock_rate: 8000,
                ..Default::default()
            };
            let audio = Arc::new(TrackLocalStaticSample::new(
                codec,
                "audio".into(),
                "camera".into(),
            ));
            remote.add_track(audio.clone()).await.unwrap();
            remote
                .set_remote_description(RTCSessionDescription::offer(offer).unwrap())
                .await
                .unwrap();
            let answer = remote.create_answer(None).await.unwrap();
            let mut gathered = remote.gathering_complete_promise().await;
            remote.set_local_description(answer).await.unwrap();
            gathered.recv().await;
            let sdp = remote.local_description().await.unwrap().sdp;
            ws.send(Message::Text(
                json!({"type":"answer","sdp":sdp}).to_string().into(),
            ))
            .await
            .unwrap();
            let mut ticks = time::interval(Duration::from_millis(20));
            loop {
                tokio::select! {
                    _=ticks.tick()=>{audio.write_sample(&Sample{data:vec![0xff;160].into(),duration:Duration::from_millis(20),..Default::default()}).await.unwrap();},
                    _=&mut done=>break
                }
            }
            remote.close().await.unwrap();
        });
        let peer = new_peer(loopback(), vec![]).await.unwrap();
        let mut stream = CameraStream::attach(session, peer);
        assert!(stream.negotiate().await.unwrap());
        let deadline = Duration::from_secs(10);
        assert!(stream.wait_for_connection(deadline).await);
        let track = time::timeout(deadline, stream.next_track())
            .await
            .unwrap()
            .unwrap();
        let mut decoded = DecodedTrack::new(track).unwrap();
        let frame = time::timeout(deadline, decoded.next_frame())
            .await
            .unwrap()
            .unwrap();
        let MediaFrame::Audio {
            pcm, sample_rate, ..
        } = frame
        else {
            panic!("expected audio")
        };
        assert_eq!(sample_rate, 8000);
        assert_eq!(pcm, vec![0; 160]);
        done_tx.send(()).unwrap();
        stream.stop().await.unwrap();
        device.await.unwrap();
    }
}
