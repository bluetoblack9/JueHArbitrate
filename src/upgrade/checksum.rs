use super::UpgradeError;

/// Incremental reader retaining at most one unfinished line, even for unrelated assets.
pub(super) struct Checksums<'a> {
    name: &'a str,
    line: Vec<u8>,
    found: Option<String>,
}
impl<'a> Checksums<'a> {
    pub fn new(name: &'a str) -> Self {
        Self {
            name,
            line: Vec::new(),
            found: None,
        }
    }
    pub fn push(&mut self, data: &[u8]) -> Result<(), UpgradeError> {
        for piece in data.split_inclusive(|&b| b == b'\n') {
            let part = piece.strip_suffix(b"\n").unwrap_or(piece);
            if self.line.len() + part.len() > 1024 * 1024 {
                return Err(UpgradeError::Verification(
                    "checksum line exceeds 1 MiB".into(),
                ));
            }
            self.line.extend_from_slice(part);
            if piece.len() != part.len() {
                self.parse_line()?;
                self.line.clear();
            }
        }
        Ok(())
    }
    fn parse_line(&mut self) -> Result<(), UpgradeError> {
        let Ok(text) = std::str::from_utf8(&self.line) else {
            return Ok(());
        };
        let mut fields = text.split_whitespace();
        let (Some(sum), Some(file), None) = (fields.next(), fields.next(), fields.next()) else {
            return Ok(());
        };
        if file.strip_prefix('*').unwrap_or(file) != self.name
            || sum.len() != 64
            || !sum.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Ok(());
        }
        if self
            .found
            .as_ref()
            .is_some_and(|old| !old.eq_ignore_ascii_case(sum))
        {
            return Err(UpgradeError::Verification(format!(
                "conflicting checksums for {}",
                self.name
            )));
        }
        self.found = Some(sum.to_ascii_lowercase());
        Ok(())
    }
    pub fn finish(mut self) -> Result<String, UpgradeError> {
        self.parse_line()?;
        self.found
            .ok_or_else(|| UpgradeError::Verification(format!("missing SHA-256 for {}", self.name)))
    }
}

#[cfg(test)]
pub(super) fn expected(data: &str, name: &str) -> Result<String, UpgradeError> {
    let mut reader = Checksums::new(name);
    reader.push(data.as_bytes())?;
    reader.finish()
}

#[test]
fn handles_split_lines_and_limits_only_one_line() {
    let hash = "a".repeat(64);
    let mut parser = Checksums::new("app");
    for chunk in format!("# ignored\n{hash} *app\r\n{hash} app")
        .as_bytes()
        .chunks(7)
    {
        parser.push(chunk).unwrap();
    }
    assert_eq!(parser.finish().unwrap(), hash);
    let mut parser = Checksums::new("app");
    parser.push(&vec![b'*'; 1024 * 1024]).unwrap();
    assert!(parser.push(b"x").is_err());
}
