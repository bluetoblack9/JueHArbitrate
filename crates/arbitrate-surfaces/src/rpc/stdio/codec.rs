use std::fmt;

use serde::{
    Deserializer,
    de::{Error, MapAccess, Visitor},
};
use serde_json::value::RawValue;

#[derive(Default)]
pub(super) struct Request<'frame> {
    pub version: String,
    pub method: String,
    pub id: i64,
    pub params: Option<&'frame RawValue>,
}

impl<'frame> Request<'frame> {
    pub(super) fn decode(frame: &'frame [u8]) -> serde_json::Result<Self> {
        let mut request = Self::default();
        let mut decoder = serde_json::Deserializer::from_slice(frame);
        decode_fields(&mut decoder, |key, value| {
            if key.eq_ignore_ascii_case("jsonrpc") {
                assign_string(&mut request.version, value)?;
            } else if key.eq_ignore_ascii_case("method") {
                assign_string(&mut request.method, value)?;
            } else if key.eq_ignore_ascii_case("id") {
                if value.get() != "null" {
                    request.id = value.get().parse().map_err(serde_json::Error::custom)?;
                }
            // Go's struct field matching also folds long s to ASCII s.
            } else if key.eq_ignore_ascii_case("params") || key.eq_ignore_ascii_case("paramſ") {
                request.params = Some(value);
            }
            Ok(())
        })?;
        decoder.end()?;
        Ok(request)
    }
}

pub(super) fn prompt_text(params: Option<&RawValue>) -> serde_json::Result<String> {
    let mut text = String::new();
    if let Some(params) = params {
        let mut decoder = serde_json::Deserializer::from_str(params.get());
        decode_fields(&mut decoder, |key, value| {
            if key.eq_ignore_ascii_case("text") {
                assign_string(&mut text, value)?;
            }
            Ok(())
        })?;
    }
    Ok(text)
}

fn assign_string(target: &mut String, value: &RawValue) -> serde_json::Result<()> {
    if value.get() != "null" {
        *target = serde_json::from_str(value.get())?;
    }
    Ok(())
}

// Visit every field in wire order so duplicates can overwrite earlier values
// and a scalar null can leave the previous value in place.
fn decode_fields<'frame>(
    decoder: impl Deserializer<'frame, Error = serde_json::Error>,
    assign: impl FnMut(&str, &'frame RawValue) -> serde_json::Result<()>,
) -> serde_json::Result<()> {
    struct Fields<F>(F);

    impl<'frame, F> Visitor<'frame> for Fields<F>
    where
        F: FnMut(&str, &'frame RawValue) -> serde_json::Result<()>,
    {
        type Value = ();

        fn expecting(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt.write_str("an object or null")
        }

        fn visit_unit<E: Error>(self) -> Result<(), E> {
            Ok(())
        }

        fn visit_map<M: MapAccess<'frame>>(mut self, mut fields: M) -> Result<(), M::Error> {
            while let Some((key, value)) = fields.next_entry::<String, &'frame RawValue>()? {
                (self.0)(&key, value).map_err(M::Error::custom)?;
            }
            Ok(())
        }
    }

    decoder.deserialize_any(Fields(assign))
}
