use reqwest::Response;
use tokio::sync::{mpsc, watch};

use crate::{Event, ProviderError, TurnDone};

use super::wire::State;

const LINE_LIMIT: usize = 1024 * 1024;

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

pub(super) async fn pump(
    response: Response,
    mut cancel: watch::Receiver<bool>,
    tx: mpsc::Sender<Event>,
    terminal: mpsc::OwnedPermit<Event>,
) {
    let result = read_turn(response, &mut cancel, &tx).await;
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
) -> Result<Option<TurnDone>, ProviderError> {
    let mut line = Line::default();
    let mut state = State::default();

    'reading: loop {
        let chunk = tokio::select! {
            biased;
            _ = tx.closed() => return Ok(None),
            _ = cancel.wait_for(|flag| *flag) => return Err(ProviderError::Cancelled),
            chunk = response.chunk() => chunk.map_err(ProviderError::transport)?,
        };
        let Some(chunk) = chunk else {
            if matches!(
                read_line(&line, &mut state, cancel, tx).await?,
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
            match read_line(&line, &mut state, cancel, tx).await? {
                LineAction::Continue => line.clear(),
                LineAction::Done => break 'reading,
                LineAction::Closed => return Ok(None),
            }
        }
    }

    drop(response);
    let (tools, done) = state.finish();
    for tool in tools {
        if !send_data_event(tx, cancel, Event::ToolCallDone(tool)).await? {
            return Ok(None);
        }
    }
    if *cancel.borrow() || cancel.has_changed().is_err() {
        return Err(ProviderError::Cancelled);
    }
    Ok(Some(done))
}

enum LineAction {
    Continue,
    Done,
    Closed,
}

async fn read_line(
    line: &Line,
    state: &mut State,
    cancel: &mut watch::Receiver<bool>,
    tx: &mpsc::Sender<Event>,
) -> Result<LineAction, ProviderError> {
    let Some(payload) = line.payload()? else {
        return Ok(LineAction::Continue);
    };
    if payload == "[DONE]" {
        return Ok(LineAction::Done);
    }
    for text in state.ingest(payload).map_err(ProviderError::Decode)? {
        if !send_data_event(tx, cancel, Event::TextDelta(text)).await? {
            return Ok(LineAction::Closed);
        }
    }
    Ok(LineAction::Continue)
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
