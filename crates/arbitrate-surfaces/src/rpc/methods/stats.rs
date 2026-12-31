use arbitrate_agent::friction;
use arbitrate_core::pricing;
use arbitrate_state::{
    atomic::unix_now_secs,
    session::{SessionHeader, Store},
};
use serde_json::{Value, json, value::RawValue};

use super::{
    Assets, decode,
    session::{SidParams, check_sid, read_error, session_not_found, validate_rust_sid},
};
use crate::rpc::{Registry, RpcError};

pub(super) fn register(registry: &mut Registry, assets: Assets) {
    super::register(registry, "stats/cache", &assets, cache);
    super::register(registry, "stats/friction", &assets, tool_friction);
}

fn resolve<'a>(
    assets: &'a Assets,
    params: Option<&RawValue>,
) -> Result<(&'a Store, String), RpcError> {
    let sid = decode::<SidParams>(params)?.sid.unwrap_or_default();
    if !sid.is_empty() {
        check_sid(&sid)?;
        validate_rust_sid(&sid)?;
        return Ok((assets.store()?, sid));
    }
    let sid = assets
        .list_sessions()?
        .into_iter()
        .next()
        .ok_or_else(|| session_not_found(""))?
        .id;
    Ok((assets.store()?, sid))
}

fn cache(assets: &Assets, params: Option<&RawValue>) -> Result<Value, RpcError> {
    let (store, sid) = resolve(assets, params)?;
    let header = store
        .load_header(&sid)
        .map_err(|err| read_error(&sid, err))?;
    Ok(cache_at(&header, unix_now_secs()))
}

fn cache_at(header: &SessionHeader, now: i64) -> Value {
    json!({
        "sid": header.id,
        "model": header.model,
        "usage": header.usage,
        "hit_ratio": header.usage.hit_ratio(),
        "cost_usd": pricing::cost(&header.model, pricing::current_tier(now), &header.usage),
    })
}

fn tool_friction(assets: &Assets, params: Option<&RawValue>) -> Result<Value, RpcError> {
    let (store, sid) = resolve(assets, params)?;
    let loaded = store.load(&sid).map_err(|err| read_error(&sid, err))?;
    Ok(json!({"sid": sid, "summary": friction::fold(&loaded.session.messages)}))
}

#[cfg(test)]
mod tests {
    use arbitrate_core::types::Usage;
    use arbitrate_state::session::Session;

    use super::*;

    #[test]
    fn cache_estimates_at_query_time_instead_of_using_locked_cost() {
        let mut header = Session::new_at("deepseek-flash", "", "", false, false, 0)
            .unwrap()
            .to_header();
        header.cumulative_cost_usd = 100.0;
        header.usage = Usage {
            prompt_tokens: 3_000_000,
            completion_tokens: 1_000_000,
            total_tokens: 4_000_000,
            prompt_cache_hit_tokens: 1_000_000,
            prompt_cache_miss_tokens: 2_000_000,
        };
        // 1970-01-01 is a Thursday. UTC 01:00 and 04:00 are 09:00 and 12:00 in Shanghai.
        let peak = cache_at(&header, 3_600);
        let off_peak = cache_at(&header, 14_400);
        // Two million miss tokens at $0.30, one million hit at $0.006, and
        // one million output at $1.20. The off-peak card costs half as much.
        assert!((peak["cost_usd"].as_f64().unwrap() - 1.806).abs() < 1e-9);
        assert!((off_peak["cost_usd"].as_f64().unwrap() - 0.903).abs() < 1e-9);
        assert!((peak["hit_ratio"].as_f64().unwrap() - 1.0 / 3.0).abs() < 1e-9);
        assert_eq!(header.cumulative_cost_usd, 100.0);
    }
}
