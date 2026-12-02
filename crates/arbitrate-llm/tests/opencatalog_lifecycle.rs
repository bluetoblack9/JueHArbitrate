#[path = "../../../tests/support/mod.rs"]
mod support;

use std::sync::Barrier;
use std::time::Duration;

use arbitrate_core::budget;
use arbitrate_core::cache::Tracker;
use arbitrate_core::pricing::{self, Tier};
use arbitrate_core::types::Usage;
use arbitrate_llm::opencatalog::{
    CatalogClient, Catalogue, Model, Snapshot, embedded, load_cached,
};
use arbitrate_llm::transport::TransportClient;
use reqwest::{Url, header::HeaderMap};
use support::TempRoot;
use support::mock_http::{MockHttp, Reply};

const PROTECTED: [&str; 3] = ["deepseek-flash", "deepseek-v4-pro", "glm-5.3"];
const SHARED: &str = "fixture-locked-cost";
const REMOVED: &str = "fixture-removed";

fn model(id: &str, context: i64, input_per_mtok: f64) -> Model {
    Model {
        id: id.into(),
        label: format!("Fixture {id}"),
        context,
        input_per_mtok,
        hit_per_mtok: 1.0,
        output_per_mtok: 7.0,
        free: false,
    }
}

fn snapshot(models: Vec<Model>) -> Snapshot {
    Snapshot {
        fetched_at: None,
        models,
    }
}

fn assert_rate(id: &str, input: f64) {
    let (card, known) = pricing::lookup_rate(id);
    assert!(known, "{id}");
    assert_eq!(card.input_miss_per_mtok, input);
    assert_eq!(card.input_hit_per_mtok, 1.0);
    assert_eq!(card.output_per_mtok, 7.0);
    assert!(card.no_off_peak_discount);
    assert_eq!(pricing::pricing_for(id, Tier::OffPeak), card);
}

fn assert_unknown(id: &str) {
    assert!(!pricing::lookup_rate(id).1, "{id}");
    assert_eq!(budget::known(id), (0, false));
}

#[tokio::test]
async fn installs_replaces_and_refreshes_a_single_publisher() {
    let protected_floor = PROTECTED.map(|id| {
        (
            pricing::lookup_rate(id),
            pricing::pricing_for(id, Tier::Standard),
            pricing::pricing_for(id, Tier::OffPeak),
            budget::known(id),
        )
    });
    assert!(protected_floor.iter().all(|floor| floor.0.1 && floor.3.1));
    let assert_protected_floor = || {
        for (id, (rate, standard, off_peak, limit)) in PROTECTED.into_iter().zip(protected_floor) {
            assert_eq!(pricing::lookup_rate(id), rate);
            assert_eq!(pricing::pricing_for(id, Tier::Standard), standard);
            assert_eq!(pricing::pricing_for(id, Tier::OffPeak), off_peak);
            assert_eq!(budget::known(id), limit);
        }
    };

    let catalogue = Catalogue::new();
    let reader = catalogue.clone();
    assert_eq!(reader.snapshot(), embedded());
    assert_eq!(reader.rows(), embedded().rows());

    let a = snapshot(vec![
        model(SHARED, 32_000, 2.0),
        model(REMOVED, 16_000, 4.0),
    ]);
    assert!(catalogue.install(a.clone()));
    assert_rate(SHARED, 2.0);
    assert_rate(REMOVED, 4.0);
    assert_eq!(budget::known(SHARED), (32_000, true));
    assert_eq!(budget::known(REMOVED), (16_000, true));

    let independently_constructed = Catalogue::default();
    assert_eq!(independently_constructed.snapshot(), a);
    assert_eq!(reader.snapshot(), a);
    assert_rate(SHARED, 2.0);
    assert_eq!(budget::known(SHARED), (32_000, true));

    assert!(!catalogue.install(snapshot(vec![])));
    assert_eq!(reader.snapshot(), a);
    assert_eq!(reader.rows(), a.rows());
    assert_rate(REMOVED, 4.0);
    assert_eq!(budget::known(REMOVED), (16_000, true));

    let tracker = Tracker::new();
    let usage = Usage {
        prompt_tokens: 1_000_000,
        total_tokens: 1_000_000,
        prompt_cache_miss_tokens: 1_000_000,
        ..Usage::default()
    };
    tracker.record(usage, SHARED, Tier::OffPeak);
    assert_eq!(tracker.last_cost(), 2.0);

    let mut items = vec![model(SHARED, 64_000, 5.0), model("", 1, 99.0)];
    items.extend(PROTECTED.map(|id| model(id, 1, 99.0)));
    let mut invalid = model("fixture-invalid-rate", 96_000, f64::NAN);
    invalid.hit_per_mtok = f64::INFINITY;
    items.push(invalid);
    let b = snapshot(items);
    assert!(catalogue.install(b));
    let b_rows = reader.rows();
    assert_eq!(b_rows.first().unwrap().id, SHARED);
    for id in PROTECTED {
        assert!(b_rows.iter().any(|row| row.id == id));
    }
    assert_unknown("");
    assert_unknown(REMOVED);
    assert!(!pricing::lookup_rate("fixture-invalid-rate").1);
    assert_eq!(budget::known("fixture-invalid-rate"), (96_000, true));
    assert_rate(SHARED, 5.0);
    assert_eq!(budget::known(SHARED), (64_000, true));
    assert_protected_floor();
    assert_eq!(tracker.last_cost(), 2.0);
    assert_eq!(tracker.cumulative_cost(), 2.0);
    tracker.record(usage, SHARED, Tier::OffPeak);
    assert_eq!(tracker.last_cost(), 5.0);
    assert_eq!(tracker.cumulative_cost(), 7.0);

    // Clones share publication, and reads return owned values.
    let barrier = Barrier::new(2);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            barrier.wait();
            for _ in 0..64 {
                let rows = reader.rows();
                assert!(matches!(rows.len(), 1 | 6));
                for row in rows.iter().take(1) {
                    let models = reader.snapshot().models;
                    assert_eq!(row.id, SHARED);
                    assert_eq!(models.first().unwrap().id, SHARED);
                    assert!(matches!(models.len(), 1 | 6));
                }
            }
        });
        barrier.wait();
        for _ in 0..64 {
            assert!(catalogue.install(snapshot(vec![model(SHARED, 64_000, 5.0)])));
        }
        worker.join().unwrap();
    });

    let no_context = snapshot(vec![model(SHARED, 0, 8.0)]);
    assert!(independently_constructed.install(no_context.clone()));
    assert_eq!(reader.snapshot(), no_context);
    assert_rate(SHARED, 8.0);
    assert_eq!(budget::known(SHARED), (0, false));
    assert_eq!(budget::limit(SHARED), budget::DEFAULT);

    assert!(catalogue.install(a));
    let only_protected = snapshot(PROTECTED.map(|id| model(id, 1, 99.0)).to_vec());
    assert!(catalogue.install(only_protected.clone()));
    assert_eq!(reader.snapshot(), only_protected);
    assert_eq!(reader.rows(), only_protected.rows());
    assert_unknown(SHARED);
    assert_unknown(REMOVED);
    assert_protected_floor();

    let root = TempRoot::new("catalogue-lifecycle");
    let cache_path = root.path.join("opencode-catalog.json");
    let blocked_parent = root.path.join("regular-file");
    std::fs::write(&blocked_parent, b"parent is a file").unwrap();
    let blocked_cache = blocked_parent.join("opencode-catalog.json");
    let server = MockHttp::start(vec![
        json_reply(200, response("fixture-from-http", 48_000, 3)),
        json_reply(403, "{}"),
        json_reply(200, "{broken"),
        Reply::Truncated {
            status: 200,
            prefix: b"{".to_vec(),
            missing: 32,
        },
        json_reply(200, response("fixture-after-disk-error", 52_000, 4)),
        json_reply(200, response("fixture-without-cache", 72_000, 6)),
        json_reply(200, response("fixture-concurrent-a", 80_000, 10)),
        json_reply(200, response("fixture-concurrent-b", 84_000, 12)),
    ]);
    let client = CatalogClient::with_options(
        Url::parse(&format!("http://{}/inference/go/v1/", server.addr)).unwrap(),
        TransportClient::new(HeaderMap::new(), false).unwrap(),
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(
        catalogue
            .refresh(&client, "fixture-key", Some(&cache_path))
            .await
            .unwrap(),
        1,
    );
    let good = reader.snapshot();
    assert_eq!(good.models.len(), 1);
    assert_eq!(good.models[0].id, "fixture-from-http");
    assert_eq!(reader.rows(), good.rows());
    assert_rate("fixture-from-http", 3.0);
    assert_eq!(budget::known("fixture-from-http"), (48_000, true));
    assert_eq!(load_cached(&cache_path), Some(good.clone()));
    let good_cache = std::fs::read(&cache_path).unwrap();

    for _ in 0..3 {
        assert!(
            catalogue
                .refresh(&client, "fixture-key", Some(&cache_path))
                .await
                .is_err()
        );
        assert_eq!(reader.snapshot(), good);
        assert_eq!(reader.rows(), good.rows());
        assert_rate("fixture-from-http", 3.0);
        assert_eq!(budget::known("fixture-from-http"), (48_000, true));
        assert_eq!(std::fs::read(&cache_path).unwrap(), good_cache);
    }

    assert_eq!(
        catalogue
            .refresh(&client, "fixture-key", Some(&blocked_cache))
            .await
            .unwrap(),
        1,
    );
    assert_eq!(reader.rows()[0].id, "fixture-after-disk-error");
    assert_eq!(reader.snapshot().models[0].id, "fixture-after-disk-error");
    assert_unknown("fixture-from-http");
    assert_rate("fixture-after-disk-error", 4.0);
    assert_eq!(budget::known("fixture-after-disk-error"), (52_000, true));
    assert_eq!(std::fs::read(&blocked_parent).unwrap(), b"parent is a file");

    assert_eq!(
        catalogue
            .refresh(&client, "fixture-key", None)
            .await
            .unwrap(),
        1
    );
    assert_eq!(reader.rows()[0].id, "fixture-without-cache");
    assert_unknown("fixture-after-disk-error");
    assert_rate("fixture-without-cache", 6.0);
    assert_eq!(budget::known("fixture-without-cache"), (72_000, true));
    assert_eq!(std::fs::read(&cache_path).unwrap(), good_cache);
    let (first, second) = tokio::join!(
        catalogue.refresh(&client, "fixture-key", Some(&cache_path)),
        independently_constructed.refresh(&client, "fixture-key", Some(&cache_path)),
    );
    assert_eq!(first.unwrap(), 1);
    assert_eq!(second.unwrap(), 1);
    let published = reader.snapshot();
    assert_eq!(load_cached(&cache_path), Some(published.clone()));
    let model = &published.models[0];
    assert!(matches!(
        model.id.as_str(),
        "fixture-concurrent-a" | "fixture-concurrent-b"
    ));
    assert_rate(&model.id, model.input_per_mtok);
    assert_eq!(budget::known(&model.id), (model.context, true));
    let removed = if model.id == "fixture-concurrent-a" {
        "fixture-concurrent-b"
    } else {
        "fixture-concurrent-a"
    };
    assert_unknown(removed);
    assert_eq!(server.requests.lock().unwrap().len(), 8);
}

fn json_reply(status: u16, body: impl Into<String>) -> Reply {
    Reply::Json {
        status,
        body: body.into(),
    }
}

fn response(id: &str, context: i64, input: u64) -> String {
    serde_json::json!({
        "data": [{
            "id": id,
            "name": id,
            "type": "chat",
            "api": {"chat-completions": {}},
            "limit": {"context": context},
            "cost": {"text": {
                "input": {"price": input, "cache": {"read": 1}},
                "output": {"price": 7}
            }}
        }]
    })
    .to_string()
}
