use super::{CameraClient, CameraSession};
use crate::{Error, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::VecDeque, time::Duration};
use tokio::{net::TcpStream, sync::mpsc, task::JoinHandle, time};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
const PING_INTERVAL: Duration = Duration::from_secs(5);
const CAPACITY: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IceCandidate {
    pub candidate: String,
    pub sdp_mid: String,
    pub sdp_m_line_index: u16,
}

impl IceCandidate {
    fn message(&self) -> Message {
        Message::Text(
            json!({"type":"candidate","candidate":self.candidate,
            "sdpMid":self.sdp_mid,"sdpMLineIndex":self.sdp_m_line_index})
            .to_string()
            .into(),
        )
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RelayEvent {
    Candidate(IceCandidate),
    Error(String),
}

enum Signal {
    Answer(String),
    Candidate(IceCandidate),
}

fn parse_signal(text: &str) -> Option<Signal> {
    let value: Value = serde_json::from_str(text).ok()?;
    if value["type"] == "answer" {
        let wire = value["payload"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| value["sdp"].as_str())?;
        let sdp = STANDARD
            .decode(wire)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .filter(|s| s.starts_with("v="))
            .unwrap_or_else(|| wire.into());
        if sdp.starts_with("v=") && sdp.lines().any(|l| l.starts_with("m=")) {
            return Some(Signal::Answer(sdp));
        }
        return None;
    }
    let candidate = value["candidate"].as_str()?.to_owned();
    if candidate.is_empty() {
        return None;
    }
    Some(Signal::Candidate(IceCandidate {
        candidate,
        sdp_mid: value["sdpMid"].as_str().unwrap_or("0").into(),
        sdp_m_line_index: value["sdpMLineIndex"]
            .as_u64()
            .and_then(|n| n.try_into().ok())
            .unwrap_or(0),
    }))
}

async fn open(session: &CameraSession) -> Result<Socket> {
    let url = session.ws_url()?;
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|_| Error::Protocol("Invalid camera websocket request".into()))?;
    request.headers_mut().insert(
        "user-agent",
        concat!("litterbot/", env!("CARGO_PKG_VERSION"))
            .parse()
            .expect("version"),
    );
    // The URL includes a session token. Keep transport errors free of URLs.
    let (socket, _) = time::timeout(ANSWER_TIMEOUT, connect_async(request))
        .await
        .map_err(|_| Error::Protocol("Camera signaling connection timed out".into()))?
        .map_err(|_| Error::Protocol("Camera signaling connection failed".into()))?;
    Ok(socket)
}

fn append_bounded(buffer: &mut VecDeque<IceCandidate>, candidate: IceCandidate) {
    if buffer.len() == CAPACITY {
        buffer.pop_front();
    }
    buffer.push_back(candidate);
}

struct Negotiated {
    answer: String,
    remote_candidates: VecDeque<IceCandidate>,
    pending: VecDeque<IceCandidate>,
    socket: Socket,
}

async fn negotiate(
    session: &CameraSession,
    offer: &str,
    incoming: &mut mpsc::Receiver<IceCandidate>,
    replay: &mut VecDeque<IceCandidate>,
) -> Result<Option<Negotiated>> {
    let mut socket = open(session).await?;
    let message = json!({"type":"offer","sdp": STANDARD.encode(offer)});
    let send = socket.send(Message::Text(message.to_string().into()));
    time::timeout(ANSWER_TIMEOUT, send)
        .await
        .map_err(|_| Error::Protocol("Camera offer send timed out".into()))?
        .map_err(|_| Error::Protocol("Camera offer send failed".into()))?;
    let handshake = async {
        let mut pending = VecDeque::new();
        for c in replay.iter() {
            if !pending.is_empty() || socket.send(c.message()).await.is_err() {
                append_bounded(&mut pending, c.clone());
            }
        }
        let mut candidates = VecDeque::new();
        let mut ping = time::interval_at(time::Instant::now() + PING_INTERVAL, PING_INTERVAL);
        loop {
            tokio::select! {
                input = socket.next() => match input {
                    Some(Ok(Message::Text(msg))) => match parse_signal(&msg) {
                        Some(Signal::Answer(answer))=>return Some(Negotiated{answer,remote_candidates:candidates,pending,socket}),
                        Some(Signal::Candidate(c))=>append_bounded(&mut candidates,c),
                        None=>{}
                    },
                    Some(Ok(Message::Close(_)))|None|Some(Err(_))=>return None,
                    Some(Ok(_))=>{}
                },
                Some(c) = incoming.recv() => {
                    append_bounded(replay,c.clone());
                    if !pending.is_empty() || socket.send(c.message()).await.is_err() {append_bounded(&mut pending,c);}
                },
                _ = ping.tick() => {let _ = socket.send(Message::Ping(Default::default())).await;}
            }
        }
    };
    Ok(time::timeout(ANSWER_TIMEOUT, handshake)
        .await
        .ok()
        .flatten())
}

/// Maintains signaling between a browser peer and the camera. Clone the candidate
/// sender before calling `start` so the browser can trickle ICE while the offer is pending.
pub struct CameraSignalingRelay {
    local: mpsc::Sender<IceCandidate>,
    local_rx: Option<mpsc::Receiver<IceCandidate>>,
    events: mpsc::Receiver<RelayEvent>,
    event_tx: Option<mpsc::Sender<RelayEvent>>,
    task: Option<JoinHandle<()>>,
}

impl Default for CameraSignalingRelay {
    fn default() -> Self {
        Self::new()
    }
}

impl CameraSignalingRelay {
    pub fn new() -> Self {
        let (local, local_rx) = mpsc::channel(CAPACITY);
        let (event_tx, events) = mpsc::channel(CAPACITY);
        Self {
            local,
            local_rx: Some(local_rx),
            events,
            event_tx: Some(event_tx),
            task: None,
        }
    }

    pub fn candidate_sender(&self) -> mpsc::Sender<IceCandidate> {
        self.local.clone()
    }

    pub async fn next_event(&mut self) -> Option<RelayEvent> {
        self.events.recv().await
    }

    /// Returns the negotiated session and decoded answer. Truncated answers are
    /// ignored; unanswered offers are replayed once on a new camera session.
    pub async fn start(
        &mut self,
        client: &CameraClient,
        offer_sdp: &str,
    ) -> Result<(CameraSession, String)> {
        if self.local_rx.is_none() {
            return Err(Error::Invalid(
                "Camera relay already started or closed".into(),
            ));
        }
        let mut replay = VecDeque::new();
        for _ in 0..2 {
            let session = client.generate_session(true).await?;
            if let Some(answer) = self.start_attempt(&session, offer_sdp, &mut replay).await? {
                return Ok((session, answer));
            }
        }
        Err(Error::Protocol(
            "Camera did not answer after two offers".into(),
        ))
    }

    /// Sends an offer using TURN credentials that the browser has already loaded
    /// from this session. Returns `None` if a fresh session and offer are needed.
    pub async fn start_with_session(
        &mut self,
        session: &CameraSession,
        offer: &str,
    ) -> Result<Option<String>> {
        self.start_attempt(session, offer, &mut VecDeque::new())
            .await
    }

    pub(super) async fn start_attempt(
        &mut self,
        session: &CameraSession,
        offer: &str,
        replay: &mut VecDeque<IceCandidate>,
    ) -> Result<Option<String>> {
        let incoming = self
            .local_rx
            .as_mut()
            .ok_or_else(|| Error::Invalid("Camera relay has closed".into()))?;
        let Some(result) = negotiate(session, offer, incoming, replay).await? else {
            return Ok(None);
        };
        let sender = self.event_tx.take().expect("pending relay");
        let local_rx = self.local_rx.take().expect("pending relay");
        for c in result.remote_candidates {
            let _ = sender.try_send(RelayEvent::Candidate(c));
        }
        self.task = Some(tokio::spawn(maintain(
            session.clone(),
            result.socket,
            local_rx,
            sender,
            result.pending,
        )));
        Ok(Some(result.answer))
    }

    /// Closing or dropping the relay also cancels an active reconnect.
    pub async fn close(&mut self) {
        self.local_rx.take();
        self.event_tx.take();
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for CameraSignalingRelay {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

async fn maintain(
    session: CameraSession,
    socket: Socket,
    mut local: mpsc::Receiver<IceCandidate>,
    events: mpsc::Sender<RelayEvent>,
    mut pending: VecDeque<IceCandidate>,
) {
    let mut socket = Some(socket);
    let mut failures = 0;
    let mut ping = time::interval_at(time::Instant::now() + PING_INTERVAL, PING_INTERVAL);
    loop {
        if let Some(c) = pending.front() {
            if socket.is_none() {
                socket = open(&session).await.ok();
            }
            if let Some(ws) = socket.as_mut()
                && matches!(
                    time::timeout(PING_INTERVAL, ws.send(c.message())).await,
                    Ok(Ok(()))
                )
            {
                pending.pop_front();
                failures = 0;
                continue;
            }
            socket = None;
            failures += 1;
            if failures >= 3 {
                let _ = events
                    .send(RelayEvent::Error(
                        "Could not deliver late camera ICE candidate".into(),
                    ))
                    .await;
                return;
            }
            time::sleep(Duration::from_millis(500 * failures)).await;
            continue;
        }
        let Some(ws) = socket.as_mut() else {
            let Some(c) = local.recv().await else { return };
            pending.push_back(c);
            continue;
        };
        tokio::select! {
            input=ws.next()=>match input {
                Some(Ok(Message::Text(text)))=> {
                    if let Some(Signal::Candidate(c))=parse_signal(&text) && events.send(RelayEvent::Candidate(c)).await.is_err() {return;}
                },
                Some(Ok(Message::Close(_))) | None | Some(Err(_))=>socket=None,
                Some(Ok(_))=>{}
            },
            candidate=local.recv()=>match candidate {
                Some(c)=>pending.push_back(c), None=>return
            },
            _=ping.tick()=>if !matches!(time::timeout(PING_INTERVAL,ws.send(Message::Ping(Default::default()))).await,Ok(Ok(()))) {
                socket=None;
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_plain_or_encoded_answers_and_skips_truncated_messages() {
        let sdp = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\n";
        for wire in [sdp.to_owned(), STANDARD.encode(sdp)] {
            let msg = json!({"type":"answer","payload":wire});
            assert!(
                matches!(parse_signal(&msg.to_string()),Some(Signal::Answer(answer)) if answer == sdp)
            );
        }
        assert!(parse_signal(r#"{"type":"answer","sdp":"v=0\r\n"}"#).is_none());
        let msg = r#"{"candidate":"candidate:1","sdpMid":null,"sdpMLineIndex":null}"#;
        assert!(
            matches!(parse_signal(msg),Some(Signal::Candidate(c)) if c.sdp_mid=="0" && c.sdp_m_line_index==0)
        );
    }

    #[tokio::test]
    async fn offers_precede_ice_and_late_candidates_reconnect() {
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let session = CameraSession::from_response(
            json!({"signalingURL":format!("ws://{addr}"),"sessionToken":"token"}),
        );
        let (closed, wait_for_close) = tokio::sync::oneshot::channel();
        let camera = tokio::spawn(async move {
            let mut ws = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            let offer: Value =
                serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(
                offer,
                json!({"type":"offer","sdp":STANDARD.encode("test offer")})
            );
            let early: Value =
                serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(early["candidate"], "early");
            ws.send(Message::Text(
                json!({"type":"candidate","candidate":"remote"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            ws.send(Message::Text(
                json!({"type":"answer","sdp":"v=0\r\nm=audio 9 RTP/AVP 0\r\n"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            ws.close(None).await.unwrap();
            // Wait for the relay to process the close frame before sending late ICE.
            let _ = ws.next().await;
            closed.send(()).unwrap();
            let mut fresh = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            let late: Value =
                serde_json::from_str(fresh.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap();
            assert_eq!(late["candidate"], "late");
        });
        let mut relay = CameraSignalingRelay::new();
        let candidate = |s: &str| IceCandidate {
            candidate: s.into(),
            sdp_mid: "0".into(),
            sdp_m_line_index: 0,
        };
        relay
            .candidate_sender()
            .send(candidate("early"))
            .await
            .unwrap();
        let answer = relay
            .start_attempt(&session, "test offer", &mut VecDeque::new())
            .await
            .unwrap()
            .unwrap();
        assert!(answer.contains("m=audio"));
        assert_eq!(
            relay.next_event().await,
            Some(RelayEvent::Candidate(candidate("remote")))
        );
        time::timeout(ANSWER_TIMEOUT, wait_for_close)
            .await
            .unwrap()
            .unwrap();
        relay
            .candidate_sender()
            .send(candidate("late"))
            .await
            .unwrap();
        time::timeout(ANSWER_TIMEOUT, camera)
            .await
            .unwrap()
            .unwrap();
        relay.close().await;
    }
}
