//! Convert the camera's H.264 video and Opus or G.711 audio tracks to frames.
use crate::{Error, Result};
use openh264::{decoder::Decoder, formats::YUVSource};
use opus_decoder::OpusDecoder;
use std::sync::Arc;
use webrtc::{
    media::io::sample_builder::SampleBuilder,
    rtp::{codecs::h264::H264Packet, packet::Packet},
    track::track_remote::TrackRemote,
};

// Cap Rust-side output allocation even if a track switches resolution mid-stream.
fn rgb_len(width: usize, height: usize) -> Result<usize> {
    width
        .checked_mul(height)
        .filter(|pixels| (1..=3840 * 2160).contains(pixels))
        .map(|pixels| pixels * 3)
        .ok_or_else(|| Error::Protocol("Unsupported camera frame dimensions".into()))
}

/// RGB24 pixels in row order, or signed 16-bit interleaved audio samples.
/// The timestamp uses the track's RTP clock (90 kHz for H.264).
pub enum MediaFrame {
    Video {
        timestamp: u32,
        width: usize,
        height: usize,
        rgb: Vec<u8>,
    },
    Audio {
        timestamp: u32,
        sample_rate: u32,
        channels: u16,
        pcm: Vec<i16>,
    },
}

enum FrameDecoder {
    H264 {
        decoder: Box<Decoder>,
        samples: SampleBuilder<H264Packet>,
    },
    Opus {
        decoder: Box<OpusDecoder>,
        channels: u16,
    },
    ALaw,
    MuLaw,
}

impl FrameDecoder {
    fn new(mime: &str, sample_rate: u32, channels: u16) -> Result<Self> {
        match mime.to_ascii_lowercase().as_str() {
            "video/h264" => Ok(Self::H264 {
                decoder: Box::new(Decoder::new().map_err(|e| Error::Protocol(e.to_string()))?),
                samples: SampleBuilder::new(128, H264Packet::default(), sample_rate),
            }),
            "audio/opus" => {
                let channels = channels.max(1);
                let decoder = OpusDecoder::new(sample_rate, usize::from(channels))
                    .map_err(|e| Error::Protocol(e.to_string()))?;
                Ok(Self::Opus {
                    decoder: Box::new(decoder),
                    channels,
                })
            }
            "audio/pcma" => Ok(Self::ALaw),
            "audio/pcmu" => Ok(Self::MuLaw),
            _ => Err(Error::Unsupported(format!("Camera decoder for {mime}"))),
        }
    }

    fn decode(&mut self, packet: Packet, sample_rate: u32) -> Result<Option<MediaFrame>> {
        let timestamp = packet.header.timestamp;
        match self {
            Self::H264 { decoder, samples } => {
                samples.push(packet);
                while let Some(sample) = samples.pop() {
                    let Some(frame) = decoder
                        .decode(&sample.data)
                        .map_err(|e| Error::Protocol(e.to_string()))?
                    else {
                        continue;
                    };
                    let (width, height) = frame.dimensions();
                    let mut rgb = vec![0; rgb_len(width, height)?];
                    frame.write_rgb8(&mut rgb);
                    return Ok(Some(MediaFrame::Video {
                        timestamp: sample.packet_timestamp,
                        width,
                        height,
                        rgb,
                    }));
                }
                Ok(None)
            }
            Self::Opus { decoder, channels } => {
                let mut pcm =
                    vec![0; decoder.max_frame_size_per_channel() * usize::from(*channels)];
                let count = decoder
                    .decode(&packet.payload, &mut pcm, false)
                    .map_err(|e| Error::Protocol(e.to_string()))?;
                pcm.truncate(count * usize::from(*channels));
                Ok(Some(MediaFrame::Audio {
                    timestamp,
                    sample_rate,
                    channels: *channels,
                    pcm,
                }))
            }
            Self::ALaw | Self::MuLaw => {
                let convert = if matches!(self, Self::ALaw) {
                    alaw
                } else {
                    mulaw
                };
                let pcm = packet.payload.iter().copied().map(convert).collect();
                Ok(Some(MediaFrame::Audio {
                    timestamp,
                    sample_rate,
                    channels: 1,
                    pcm,
                }))
            }
        }
    }
}

fn mulaw(encoded: u8) -> i16 {
    let u = !encoded;
    let amplitude = (((i32::from(u & 15) << 3) + 132) << ((u >> 4) & 7)) - 132;
    if u & 128 != 0 {
        -(amplitude as i16)
    } else {
        amplitude as i16
    }
}

fn alaw(encoded: u8) -> i16 {
    let a = encoded ^ 0x55;
    let segment = (a >> 4) & 7;
    let base = i32::from(a & 15) << 4;
    let amplitude = match segment {
        0 => base + 8,
        n => (base + 264) << (n - 1),
    };
    if a & 128 == 0 {
        -(amplitude as i16)
    } else {
        amplitude as i16
    }
}

/// A track with its decoder. Call `next_frame` repeatedly while the stream is open.
pub struct DecodedTrack {
    track: Arc<TrackRemote>,
    decoder: FrameDecoder,
    sample_rate: u32,
}

impl DecodedTrack {
    pub fn new(track: Arc<TrackRemote>) -> Result<Self> {
        let codec = track.codec().capability;
        let decoder = FrameDecoder::new(&codec.mime_type, codec.clock_rate, codec.channels)?;
        Ok(Self {
            track,
            decoder,
            sample_rate: codec.clock_rate,
        })
    }

    pub async fn next_frame(&mut self) -> Result<MediaFrame> {
        loop {
            let (packet, _) = self
                .track
                .read_rtp()
                .await
                .map_err(|_| Error::Protocol("Could not read camera track".into()))?;
            if let Some(frame) = self.decoder.decode(packet, self.sample_rate)? {
                return Ok(frame);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use webrtc::rtp::header::Header;

    fn packet(bytes: &[u8], sequence: u16, timestamp: u32) -> Packet {
        Packet {
            header: Header {
                marker: true,
                sequence_number: sequence,
                timestamp,
                ..Default::default()
            },
            payload: bytes.to_vec().into(),
        }
    }

    #[test]
    fn rgb_allocations_are_checked() {
        assert_eq!(rgb_len(1920, 1080).unwrap(), 1920 * 1080 * 3);
        assert!(rgb_len(0, 1080).is_err());
        assert!(rgb_len(4096, 4096).is_err());
        assert!(rgb_len(usize::MAX, 1080).is_err());
    }

    #[test]
    fn g711_known_samples() {
        assert_eq!(
            [mulaw(0xff), mulaw(0x7f), mulaw(0), mulaw(0x80)],
            [0, 0, -32124, 32124]
        );
        assert_eq!(
            [alaw(0xd5), alaw(0x55), alaw(0xaa), alaw(0x2a)],
            [8, -8, 32256, -32256]
        );
    }

    #[test]
    fn opus_silence_decodes_as_stereo_pcm() {
        let mut decoder = FrameDecoder::new("audio/opus", 48000, 2).unwrap();
        let frame = decoder
            .decode(packet(&[0xf8, 0xff, 0xfe], 1, 100), 48000)
            .unwrap();
        let Some(MediaFrame::Audio {
            timestamp,
            channels,
            pcm,
            ..
        }) = frame
        else {
            panic!("expected audio")
        };
        assert_eq!(timestamp, 100);
        assert_eq!(channels, 2);
        assert_eq!(pcm.len(), 960 * 2);
    }

    #[test]
    fn depacketizes_and_decodes_an_h264_rgb_frame() {
        use openh264::{encoder::Encoder, formats::YUVBuffer};
        use webrtc::rtp::{codecs::h264::H264Payloader, packetizer::Payloader};
        let mut encoder = Encoder::new().unwrap();
        let mut payloader = H264Payloader::default();
        let mut decoder = FrameDecoder::new("video/H264", 90_000, 0).unwrap();
        let mut sequence = 0;
        for i in 0..4 {
            let annex_b = encoder.encode(&YUVBuffer::new(32, 32)).unwrap().to_vec();
            let fragments = payloader.payload(200, &annex_b.into()).unwrap();
            for (n, fragment) in fragments.iter().enumerate() {
                let mut p = packet(fragment, sequence, i * 3000);
                p.header.marker = n + 1 == fragments.len();
                sequence += 1;
                if let Some(MediaFrame::Video {
                    width, height, rgb, ..
                }) = decoder.decode(p, 90_000).unwrap()
                {
                    assert_eq!((width, height, rgb.len()), (32, 32, 32 * 32 * 3));
                    return;
                }
            }
        }
        panic!("expected decoded H.264 video");
    }
}
