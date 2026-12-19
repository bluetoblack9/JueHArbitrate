//! Session-to-draft extraction, evidence verification, and novelty filtering.

mod auto;
mod batch;
mod distiller;
mod funnel;

use serde::de::{Deserialize, Deserializer, MapAccess, Visitor, value::MapAccessDeserializer};

pub use auto::*;
pub use distiller::{DistillError, Distiller, FilterDecision, PROMPT_REV, render_skill_md};
pub use funnel::{
    GREY_THRESHOLD, GateResult, REJECT_THRESHOLD, Rejection, SkillCandidate, check_novelty,
    mechanical_gate, nearest_skill, parse_skill_candidates, render_transcript, trigram_jaccard,
    verify_evidence,
};

// Derived struct deserializers also accept positional arrays. Both model
// responses require named fields, including each entry in a candidate list.
struct JsonObject<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for JsonObject<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = JsonObject<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(JsonObject)
            }
        }
        deserializer.deserialize_map(ObjectVisitor(std::marker::PhantomData))
    }
}
