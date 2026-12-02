use std::fmt;
use std::marker::PhantomData;

use reqwest::{RequestBuilder, Response};
use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer};
use tokio::sync::{mpsc, watch};

use crate::{Event, ProviderError, TurnDone};

const LINE_LIMIT: usize = 1024 * 1024;

// Serde's derived struct deserializer also accepts sequences. The wire
// protocol requires objects, so pass only a map to the derived deserializer.
pub(crate) struct WireObject<T>(pub(crate) T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for WireObject<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = WireObject<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(WireObject)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

pub(crate) fn decode_error(provider: &str, error: serde_json::Error) -> ProviderError {
    let safe = <serde_json::Error as serde::de::Error>::custom(format_args!(
        "invalid {provider} SSE JSON ({:?}) at line {} column {}",
        error.classify(),
        error.line(),
        error.column()
    ));
    ProviderError::Decode(safe)
}

pub(crate) trait Decoder: Send + 'static {
    fn ingest(&mut self, payload: &str) -> Result<Vec<Event>, ProviderError>;
    fn is_finished(&self) -> bool;
    fn finish(self) -> Option<(Vec<Event>, TurnDone)>;
}

#[derive(Default)]
struct Line(Vec<u8>);

impl Line {
    fn push(&mut self, bytes: &[u8]) -> Result<(), ProviderError> {
        if bytes.len() > LINE_LIMIT - self.0.len() {
            return Err(ProviderError::InvalidStream("SSE line exceeds 1 MiB"));
        }
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    fn payload(&self) -> Result<Option<&str>, ProviderError> {
        let Some(data) = self.0.strip_prefix(b"data:") else {
            return Ok(None);
        };
        let payload = std::str::from_utf8(data)
            .map_err(|_| ProviderError::InvalidStream("SSE data is not UTF-8"))?
            .trim();
        Ok((!payload.is_empty()).then_some(payload))
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

pub(crate) async fn open(
    builder: RequestBuilder,
    mut cancel: watch::Receiver<bool>,
    decoder: impl Decoder,
) -> Result<mpsc::Receiver<Event>, ProviderError> {
    if *cancel.borrow() || cancel.has_changed().is_err() {
        return Err(ProviderError::Cancelled);
    }
    let response = tokio::select! {
        biased;
        _ = cancel.wait_for(|flag| *flag) => return Err(ProviderError::Cancelled),
        response = builder.send() => response.map_err(ProviderError::transport)?,
    };
    if !response.status().is_success() {
        return Err(ProviderError::HttpStatus {
            status: response.status().as_u16(),
        });
    }

    let (tx, rx) = mpsc::channel(16);
    // Reserve the terminal slot before starting the background reader.
    let terminal = tx
        .clone()
        .reserve_owned()
        .await
        .map_err(|_| ProviderError::InvalidStream("event receiver closed during setup"))?;
    tokio::spawn(pump(response, cancel, tx, terminal, decoder));
    Ok(rx)
}

async fn pump(
    response: Response,
    mut cancel: watch::Receiver<bool>,
    tx: mpsc::Sender<Event>,
    terminal: mpsc::OwnedPermit<Event>,
    decoder: impl Decoder,
) {
    let result = read_turn(response, &mut cancel, &tx, decoder).await;
    let event = match result {
        Ok(Some(done)) => Event::TurnDone(done),
        Ok(None) => return,
        Err(error) => Event::ErrorEvent(error),
    };
    if !tx.is_closed() {
        drop(terminal.send(event));
    }
}

async fn read_turn(
    mut response: Response,
    cancel: &mut watch::Receiver<bool>,
    tx: &mpsc::Sender<Event>,
    mut decoder: impl Decoder,
) -> Result<Option<TurnDone>, ProviderError> {
    let mut line = Line::default();

    'reading: loop {
        let chunk = tokio::select! {
            biased;
            _ = tx.closed() => return Ok(None),
            _ = cancel.wait_for(|flag| *flag) => return Err(ProviderError::Cancelled),
            chunk = response.chunk() => chunk.map_err(ProviderError::transport)?,
        };
        let Some(chunk) = chunk else {
            if matches!(
                read_line(&line, &mut decoder, cancel, tx).await?,
                LineAction::Closed
            ) {
                return Ok(None);
            }
            break;
        };
        for part in chunk.split_inclusive(|byte| *byte == b'\n') {
            let Some(bytes) = part.strip_suffix(b"\n") else {
                line.push(part)?;
                continue;
            };
            line.push(bytes)?;
            match read_line(&line, &mut decoder, cancel, tx).await? {
                LineAction::Continue => line.clear(),
                LineAction::Done => break 'reading,
                LineAction::Closed => return Ok(None),
            }
        }
    }

    drop(response);
    let done = if let Some((events, done)) = decoder.finish() {
        for event in events {
            if !send_data_event(tx, cancel, event).await? {
                return Ok(None);
            }
        }
        Some(done)
    } else {
        None
    };
    if *cancel.borrow() || cancel.has_changed().is_err() {
        return Err(ProviderError::Cancelled);
    }
    Ok(done)
}

enum LineAction {
    Continue,
    Done,
    Closed,
}

async fn read_line(
    line: &Line,
    decoder: &mut impl Decoder,
    cancel: &mut watch::Receiver<bool>,
    tx: &mpsc::Sender<Event>,
) -> Result<LineAction, ProviderError> {
    let Some(payload) = line.payload()? else {
        return Ok(LineAction::Continue);
    };
    for event in decoder.ingest(payload)? {
        if !send_data_event(tx, cancel, event).await? {
            return Ok(LineAction::Closed);
        }
    }
    if decoder.is_finished() {
        Ok(LineAction::Done)
    } else {
        Ok(LineAction::Continue)
    }
}

async fn send_data_event(
    tx: &mpsc::Sender<Event>,
    cancel: &mut watch::Receiver<bool>,
    event: Event,
) -> Result<bool, ProviderError> {
    tokio::select! {
        biased;
        _ = cancel.wait_for(|flag| *flag) => Err(ProviderError::Cancelled),
        result = tx.send(event) => Ok(result.is_ok()),
    }
}

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

#[cfg(test)]
mod decoder_tests {
    use super::*;

    #[derive(Default)]
    struct Probe {
        stopped: bool,
        cancel_on_finish: Option<watch::Sender<bool>>,
    }

    impl Decoder for Probe {
        fn ingest(&mut self, payload: &str) -> Result<Vec<Event>, ProviderError> {
            self.stopped = payload == "provider-stop";
            if self.stopped {
                Ok(Vec::new())
            } else {
                Ok(vec![Event::TextDelta(payload.into())])
            }
        }

        fn is_finished(&self) -> bool {
            self.stopped
        }

        fn finish(self) -> Option<(Vec<Event>, TurnDone)> {
            if let Some(cancel) = self.cancel_on_finish {
                cancel.send(true).unwrap();
            }
            self.stopped.then(|| {
                (
                    Vec::new(),
                    TurnDone {
                        finish_reason: "fixture".into(),
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                    },
                )
            })
        }
    }

    #[tokio::test]
    async fn decoder_owns_stop_marker_and_clean_eof_policy() {
        let (tx, mut rx) = mpsc::channel(2);
        let (_cancel, mut signal) = watch::channel(false);
        let mut decoder = Probe::default();
        let mut line = Line::default();
        line.push(b"data: [DONE]").unwrap();
        assert!(matches!(
            read_line(&line, &mut decoder, &mut signal, &tx)
                .await
                .unwrap(),
            LineAction::Continue
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(Event::TextDelta(text)) if text == "[DONE]"
        ));
        assert!(Probe::default().finish().is_none());
        line.clear();
        line.push(b"data: provider-stop").unwrap();
        assert!(matches!(
            read_line(&line, &mut decoder, &mut signal, &tx)
                .await
                .unwrap(),
            LineAction::Done
        ));
        assert_eq!(decoder.finish().unwrap().1.finish_reason, "fixture");
    }

    #[tokio::test]
    async fn decoder_cancellation_wins_during_silent_eof() {
        use std::time::Duration;

        let server = mock_http::MockHttp::start(vec![mock_http::Reply::Sse {
            chunks: Vec::new(),
            delay_ms: 0,
        }]);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let builder = client.post(format!("http://{}", server.addr));
        let (cancel, signal) = watch::channel(false);
        let probe = Probe {
            cancel_on_finish: Some(cancel),
            ..Probe::default()
        };
        let wait = Duration::from_secs(3);
        let mut events = tokio::time::timeout(wait, open(builder, signal, probe))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(wait, events.recv()).await.unwrap(),
            Some(Event::ErrorEvent(ProviderError::Cancelled))
        ));
        assert!(
            tokio::time::timeout(wait, events.recv())
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future, time::Duration};

    #[test]
    fn line_joins_split_utf8_and_trims_unicode_space() {
        let mut line = Line::default();
        line.push("data:\u{2003}".as_bytes()).unwrap();
        let text = "甲".as_bytes();
        line.push(&text[..2]).unwrap();
        line.push(&text[2..]).unwrap();
        line.push("\u{2003}\r".as_bytes()).unwrap();
        assert_eq!(line.payload().unwrap(), Some("甲"));
    }

    #[test]
    fn only_active_data_payload_requires_valid_utf8() {
        let mut ignored = Line::default();
        ignored.push(b": \xff").unwrap();
        assert_eq!(ignored.payload().unwrap(), None);

        let mut invalid = Line::default();
        invalid.push(b"data: \xff").unwrap();
        assert!(matches!(
            invalid.payload(),
            Err(ProviderError::InvalidStream(_))
        ));

        let mut empty = Line::default();
        empty.push("data: \u{2003}\r".as_bytes()).unwrap();
        assert_eq!(empty.payload().unwrap(), None);
    }

    #[test]
    fn line_byte_limit_includes_cr_and_is_enforced_before_lf() {
        let mut line = Line::default();
        let mut comment = vec![b'x'; LINE_LIMIT - 1];
        comment[0] = b':';
        line.push(&comment).unwrap();
        line.push(b"\r").unwrap();
        assert_eq!(line.payload().unwrap(), None);
        assert!(matches!(
            line.push(b"x"),
            Err(ProviderError::InvalidStream(_))
        ));
    }

    #[tokio::test]
    async fn cancellation_interrupts_an_already_pending_send() {
        let (tx, rx) = mpsc::channel(16);
        let terminal = tx.clone().reserve_owned().await.unwrap();
        let (cancel, mut signal) = watch::channel(false);
        for index in 0..15 {
            tx.try_send(Event::TextDelta(index.to_string())).unwrap();
        }
        let send = send_data_event(&tx, &mut signal, Event::TextDelta("overflow".into()));
        tokio::pin!(send);
        tokio::select! {
            biased;
            result = &mut send => panic!("send should be pending, got {result:?}"),
            () = future::ready(()) => {}
        }
        cancel.send(true).unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), send)
                .await
                .unwrap(),
            Err(ProviderError::Cancelled)
        ));
        assert_eq!(rx.len(), 15);
        drop(terminal);
    }
}
