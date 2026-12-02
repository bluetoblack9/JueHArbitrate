use std::collections::BTreeMap;

use arbitrate_core::{budget, pricing};
use arbitrate_llm::opencatalog::{Snapshot, embedded};

#[test]
fn embedded_catalogue_reads_compiled_tables_even_with_live_overrides() {
    let id = pricing::MODEL_OPENCODE_V41_FLASH;
    let initial = embedded();
    pricing::set_model_rates(BTreeMap::from([(
        id.to_owned(),
        pricing::ModelPricing {
            input_miss_per_mtok: 987.0,
            ..pricing::ModelPricing::default()
        },
    )]));
    budget::set_limits(BTreeMap::from([(id.to_owned(), 77)]));
    let active_rate = pricing::lookup_rate(id);
    let active_context = budget::known(id);
    let from_compiled = embedded();
    pricing::set_model_rates(BTreeMap::new());
    budget::set_limits(BTreeMap::new());

    assert_eq!(active_rate.0.input_miss_per_mtok, 987.0);
    assert_eq!(active_context, (77, true));
    assert_eq!(from_compiled, initial);
    assert!(initial.fetched_at.is_none());
    assert_eq!(initial.models.len(), pricing::OPENCODE_GO_MODELS.len());
    assert_eq!(initial.models[0].id, id);
    for ((model, row), expected) in initial
        .models
        .iter()
        .zip(initial.rows())
        .zip(pricing::OPENCODE_GO_MODELS)
    {
        assert_eq!(row.id, expected.id);
        assert_eq!(row.label, expected.label);
        assert_eq!(model.context, budget::known(expected.id).0);
        assert!(model.context > 0);
        let (rate, known) = pricing::lookup_rate(expected.id);
        assert!(known);
        assert_eq!(model.input_per_mtok, rate.input_miss_per_mtok);
        assert_eq!(model.hit_per_mtok, rate.input_hit_per_mtok);
        assert_eq!(model.output_per_mtok, rate.output_per_mtok);
        assert_eq!(model.free, model.id.ends_with("-free"));
    }
}

#[test]
fn snapshot_uses_strict_age_boundaries_and_rejects_future_times() {
    let models = embedded().models;
    let at = 2_000_000;
    let snapshot = Snapshot {
        fetched_at: Some(at),
        models,
    };
    assert!(!snapshot.fresh(at - 1));
    assert!(!snapshot.usable(at - 1));
    assert!(snapshot.fresh(at));
    assert!(snapshot.fresh(at + 86_399));
    assert!(!snapshot.fresh(at + 86_400));
    assert!(snapshot.usable(at + 86_400));
    assert!(snapshot.usable(at + 604_799));
    assert!(!snapshot.usable(at + 604_800));
    assert!(!embedded().fresh(at));
    assert!(!embedded().usable(at));
    let empty = Snapshot {
        models: Vec::new(),
        ..snapshot
    };
    assert!(empty.fresh(at));
    assert!(!empty.usable(at));
}
