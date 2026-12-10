//! Bounded LSP `Content-Length` framing (`8 KiB` line / `64` headers / `64 MiB` body).

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::{LspError, MAX_HEADER_LINE_BYTES, MAX_HEADER_LINES, MAX_MESSAGE_BYTES};

/// Encodes `body` into a single `Content-Length` framed byte buffer.
pub fn frame_bytes(body: &[u8]) -> Vec<u8> {
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut out = Vec::with_capacity(header.len() + body.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(body);
    out
}

/// Writes one `Content-Length` framed LSP message and flushes `writer`.
pub async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    body: &[u8],
) -> Result<(), LspError> {
    let framed = frame_bytes(body);
    writer
        .write_all(&framed)
        .await
        .map_err(|e| LspError::Io(format!("write frame: {e}")))?;
    writer
        .flush()
        .await
        .map_err(|e| LspError::Io(format!("flush frame: {e}")))?;
    Ok(())
}

/// Reads one bounded `Content-Length` framed JSON body from `reader`.
pub async fn read_message<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Vec<u8>, LspError> {
    let mut content_length: Option<usize> = None;
    let mut header_count = 0usize;

    loop {
        let line = read_bounded_line(reader, MAX_HEADER_LINE_BYTES).await?;
        let Some(mut line_bytes) = line else {
            return Err(LspError::Closed);
        };
        while matches!(line_bytes.last(), Some(b'\n' | b'\r')) {
            line_bytes.pop();
        }
        if line_bytes.is_empty() {
            break;
        }
        header_count += 1;
        if header_count > MAX_HEADER_LINES {
            return Err(LspError::Framing(format!(
                "too many header lines (> {MAX_HEADER_LINES})"
            )));
        }

        let line_str = std::str::from_utf8(&line_bytes)
            .map_err(|_| LspError::Framing("non-UTF-8 header line".into()))?;
        let Some((name, val)) = line_str.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("Content-Length") {
            let trimmed = val.trim();
            if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                return Err(LspError::Framing(format!(
                    "invalid Content-Length {trimmed:?}"
                )));
            }
            let n: usize = trimmed
                .parse()
                .map_err(|e| LspError::Framing(format!("parse Content-Length {trimmed:?}: {e}")))?;
            if n > MAX_MESSAGE_BYTES {
                return Err(LspError::Framing(format!(
                    "Content-Length {n} exceeds limit {MAX_MESSAGE_BYTES}"
                )));
            }
            if let Some(prev) = content_length
                && prev != n
            {
                return Err(LspError::Framing(format!(
                    "conflicting duplicate Content-Length headers ({prev} vs {n})"
                )));
            }
            content_length = Some(n);
        }
    }

    let Some(len) = content_length else {
        return Err(LspError::Framing("missing Content-Length header".into()));
    };
    let mut body = vec![0u8; len];
    match reader.read_exact(&mut body).await {
        Ok(_) => Ok(body),
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => Err(LspError::Closed),
        Err(err) => Err(LspError::Io(format!("read body: {err}"))),
    }
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, LspError> {
    let mut line = Vec::new();
    loop {
        let avail = reader
            .fill_buf()
            .await
            .map_err(|e| LspError::Io(format!("read header: {e}")))?;
        if avail.is_empty() {
            if line.is_empty() {
                return Ok(None);
            }
            return Err(LspError::Closed);
        }
        if let Some(nl_pos) = avail.iter().position(|&b| b == b'\n') {
            let take = nl_pos + 1;
            if line.len().saturating_add(take) > max_bytes {
                return Err(LspError::Framing(format!(
                    "header line exceeds {max_bytes} bytes"
                )));
            }
            line.extend_from_slice(&avail[..take]);
            reader.consume(take);
            return Ok(Some(line));
        }
        let take = avail.len();
        if line.len().saturating_add(take) > max_bytes {
            return Err(LspError::Framing(format!(
                "header line exceeds {max_bytes} bytes"
            )));
        }
        line.extend_from_slice(avail);
        reader.consume(take);
    }
}
