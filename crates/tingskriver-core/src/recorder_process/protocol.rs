//! The messages between the app and the recorder.
//!
//! After an update a new app talks to the recorder the old app started, so
//! this is a compatibility boundary: never rename or remove a field, a message
//! or a command, never change a meaning. New fields need a default, and an
//! unknown message or command is ignored or refused, never fatal. Raise
//! [`PROTOCOL`] for an addition the other side must know about, and
//! [`OLDEST_PROTOCOL`] only when no supported version speaks the old one. The
//! tests pin the text of version 1.

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::audio::recording_commands::RecordingSnapshot;

/// The protocol this build speaks.
pub const PROTOCOL: u32 = 1;
/// The oldest protocol this build still understands.
pub const OLDEST_PROTOCOL: u32 = 1;

/// Status and events are small; anything larger is not ours.
const FRAME_LIMIT: usize = 256 * 1024;

/// From the app to the recorder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// First on every connection.
    Hello {
        protocol: u32,
        version: String,
    },
    Request {
        id: u64,
        command: Command,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "snake_case")]
pub enum Command {
    Start {
        #[serde(default)]
        title: Option<String>,
    },
    Pause,
    Resume,
    Stop,
    /// Exit; refused while a recording runs.
    Quit,
    #[serde(other)]
    Unknown,
}

/// From the recorder to the app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// The answer to `Hello`.
    Welcome {
        protocol: u32,
        version: String,
        #[serde(default)]
        snapshot: RecordingSnapshot,
    },
    /// Time, levels and devices, about ten times a second.
    Snapshot {
        #[serde(default)]
        snapshot: RecordingSnapshot,
    },
    /// One of core's events. `seq` rises; the important ones are sent again
    /// on a new connection.
    Event {
        seq: u64,
        event: String,
        #[serde(default)]
        payload: serde_json::Value,
    },
    /// The answer to a `Request`; no `error` means it worked.
    Response {
        id: u64,
        #[serde(default)]
        error: Option<String>,
    },
    #[serde(other)]
    Unknown,
}

/// Can this build talk to a peer that speaks `protocol`? A newer peer keeps
/// understanding us, so only an older one can be out of reach.
pub fn supported(protocol: u32) -> bool {
    protocol >= OLDEST_PROTOCOL
}

pub(crate) async fn write_frame<S, T>(stream: &mut S, message: &T) -> std::io::Result<()>
where
    S: AsyncWrite + Unpin,
    T: Serialize,
{
    let data = serde_json::to_vec(message).map_err(std::io::Error::other)?;
    if data.len() > FRAME_LIMIT {
        return Err(std::io::Error::other("message too large"));
    }
    stream.write_u32(data.len() as u32).await?;
    stream.write_all(&data).await?;
    stream.flush().await
}

/// Not cancel safe: read frames in a loop of their own.
pub(crate) async fn read_frame<S, T>(stream: &mut S) -> std::io::Result<T>
where
    S: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let len = stream.read_u32().await? as usize;
    if len > FRAME_LIMIT {
        return Err(std::io::Error::other("message too large"));
    }
    let mut data = vec![0; len];
    stream.read_exact(&mut data).await?;
    serde_json::from_slice(&data).map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_value, json, to_value};

    /// What version 1 wrote. If this test fails, an app that has just been
    /// updated can no longer talk to the recorder that is still running:
    /// make the change additive instead of editing the text here.
    #[test]
    fn protocol_1_is_pinned() {
        let client = [
            (
                ClientMessage::Hello {
                    protocol: 1,
                    version: "0.5.5".into(),
                },
                json!({"type": "hello", "protocol": 1, "version": "0.5.5"}),
            ),
            (
                ClientMessage::Request {
                    id: 7,
                    command: Command::Start {
                        title: Some("Møde".into()),
                    },
                },
                json!({"type": "request", "id": 7, "command": {"name": "start", "title": "Møde"}}),
            ),
            (
                ClientMessage::Request {
                    id: 8,
                    command: Command::Pause,
                },
                json!({"type": "request", "id": 8, "command": {"name": "pause"}}),
            ),
            (
                ClientMessage::Request {
                    id: 9,
                    command: Command::Resume,
                },
                json!({"type": "request", "id": 9, "command": {"name": "resume"}}),
            ),
            (
                ClientMessage::Request {
                    id: 10,
                    command: Command::Stop,
                },
                json!({"type": "request", "id": 10, "command": {"name": "stop"}}),
            ),
            (
                ClientMessage::Request {
                    id: 11,
                    command: Command::Quit,
                },
                json!({"type": "request", "id": 11, "command": {"name": "quit"}}),
            ),
        ];
        for (message, text) in client {
            assert_eq!(to_value(&message).unwrap(), text);
            assert_eq!(from_value::<ClientMessage>(text).unwrap(), message);
        }
        let snapshot = RecordingSnapshot {
            is_recording: true,
            is_stopping: false,
            is_paused: true,
            active_seconds: 61.5,
            microphone: Some("Headset".into()),
            system: None,
            microphone_level: 0.5,
            system_level: 0.25,
            storage_error: None,
            meeting_name: Some("Møde".into()),
        };
        let snapshot_text = json!({
            "is_recording": true, "is_stopping": false, "is_paused": true,
            "active_seconds": 61.5, "microphone": "Headset", "system": null,
            "microphone_level": 0.5, "system_level": 0.25,
            "storage_error": null, "meeting_name": "Møde",
        });
        let server = [
            (
                ServerMessage::Welcome {
                    protocol: 1,
                    version: "0.5.5".into(),
                    snapshot: snapshot.clone(),
                },
                json!({"type": "welcome", "protocol": 1, "version": "0.5.5", "snapshot": snapshot_text}),
            ),
            (
                ServerMessage::Snapshot { snapshot },
                json!({"type": "snapshot", "snapshot": snapshot_text}),
            ),
            (
                ServerMessage::Event {
                    seq: 3,
                    event: "recording-paused".into(),
                    payload: json!({"message": "x"}),
                },
                json!({"type": "event", "seq": 3, "event": "recording-paused", "payload": {"message": "x"}}),
            ),
            (
                ServerMessage::Response {
                    id: 7,
                    error: Some("nej".into()),
                },
                json!({"type": "response", "id": 7, "error": "nej"}),
            ),
        ];
        for (message, text) in server {
            assert_eq!(to_value(&message).unwrap(), text);
            assert_eq!(from_value::<ServerMessage>(text).unwrap(), message);
        }
    }

    #[test]
    fn additions_from_a_newer_side_are_not_fatal() {
        assert_eq!(
            from_value::<ServerMessage>(json!({"type": "chapters", "marks": [1, 2]})).unwrap(),
            ServerMessage::Unknown
        );
        assert_eq!(
            from_value::<ClientMessage>(
                json!({"type": "request", "id": 1, "command": {"name": "bookmark", "at": 3}})
            )
            .unwrap(),
            ClientMessage::Request {
                id: 1,
                command: Command::Unknown
            }
        );
        // New fields are ignored and missing ones get a default.
        let ServerMessage::Snapshot { snapshot } = from_value(
            json!({"type": "snapshot", "snapshot": {"is_recording": true, "gain": 2}, "x": 1}),
        )
        .unwrap() else {
            panic!("a snapshot");
        };
        assert!(snapshot.is_recording && !snapshot.is_paused);
        assert!(supported(PROTOCOL + 1) && !supported(OLDEST_PROTOCOL - 1));
    }

    #[tokio::test]
    async fn frames_round_trip_and_oversized_ones_are_refused() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        let message = ClientMessage::Request {
            id: 1,
            command: Command::Stop,
        };
        write_frame(&mut a, &message).await.unwrap();
        assert_eq!(
            read_frame::<_, ClientMessage>(&mut b).await.unwrap(),
            message
        );
        a.write_u32(FRAME_LIMIT as u32 + 1).await.unwrap();
        assert!(read_frame::<_, ClientMessage>(&mut b).await.is_err());
    }
}
