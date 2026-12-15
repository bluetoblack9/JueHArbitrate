//! The public JSONL protocol is deliberately independent of the internal event DTO.
use arbitrate_agent::Event;
use arbitrate_core::types::Usage;
use serde_json::{Value, json};
use std::io::{self, Write};

pub fn emit(out: &mut impl Write, mut row: Value) -> io::Result<()> {
    row.as_object_mut().expect("flat event").retain(|_, value| {
        !(value.is_null()
            || value.as_str() == Some("")
            || value.as_bool() == Some(false)
            || value.as_i64() == Some(0))
    });
    serde_json::to_writer(&mut *out, &row)?;
    out.write_all(b"\n")?;
    out.flush()
}

pub fn project(ev: &Event, cumulative: Usage, session: Option<&str>) -> Option<Value> {
    Some(match ev {
        Event::AgentStart
        | Event::MessageStart { .. }
        | Event::MessageEnd { .. }
        | Event::PlanProposalApproved { .. }
        | Event::PlanProposalAdjustRequested { .. }
        | Event::PlanProposalCancelled
        | Event::PlanStepUpdated { .. } => return None,
        Event::TurnStart { index } => json!({"type":"turn_start","index":index}),
        Event::MessageDelta { delta, reasoning } => {
            json!({"type":if *reasoning {"reasoning_delta"}else{"text_delta"},"delta":delta})
        }
        Event::ToolExecStart {
            call_id,
            name,
            args,
        } => json!({"type":"tool_start","id":call_id,"name":name,"args":args}),
        Event::ToolDelta {
            call_id,
            name,
            delta,
            reasoning,
        } => {
            json!({"type":"tool_delta","id":call_id,"name":name,"delta":delta,"reasoning":reasoning})
        }
        Event::ToolExecEnd {
            call_id,
            name,
            err: Some(err),
            ..
        } => json!({"type":"tool_end","id":call_id,"name":name,"error":err}),
        Event::ToolExecEnd {
            call_id,
            name,
            result,
            ..
        } => {
            json!({"type":"tool_end","id":call_id,"name":name,"result":result,"bytes":result.len()})
        }
        Event::TurnEnd {
            index,
            usage,
            tool_calls,
        } => json!({"type":"turn_end","index":index,"tool_calls":tool_calls,
            "prompt_tokens":usage.prompt_tokens,"completion_tokens":usage.completion_tokens,"cache_hit_tokens":usage.prompt_cache_hit_tokens}),
        Event::AgentEnd {
            turns, tool_calls, ..
        } => json!({"type":"agent_end","turns":turns,"tool_calls":tool_calls,"session_id":session,
            "prompt_tokens":cumulative.prompt_tokens,"completion_tokens":cumulative.completion_tokens,"cache_hit_tokens":cumulative.prompt_cache_hit_tokens}),
        Event::ErrorEvent { err } => json!({"type":"error","error":err}),
    })
}

#[test]
fn tool_frames_count_bytes_and_keep_errors_distinct() {
    let project_line = |ev| {
        let mut bytes = Vec::new();
        emit(&mut bytes, project(&ev, Usage::default(), None).unwrap()).unwrap();
        serde_json::from_slice::<Value>(&bytes).unwrap()
    };
    let end = |err| Event::ToolExecEnd {
        call_id: "t".into(),
        name: "write".into(),
        args: "secret".into(),
        result: "拒绝".into(),
        err,
    };
    assert_eq!(
        project_line(end(None)),
        json!({"type":"tool_end","id":"t","name":"write","result":"拒绝","bytes":6})
    );
    assert_eq!(
        project_line(end(Some("fail".into()))),
        json!({"type":"tool_end","id":"t","name":"write","error":"fail"})
    );
    assert_eq!(
        project_line(Event::ToolDelta {
            call_id: "t".into(),
            name: "think".into(),
            reasoning: false,
            delta: "x".into()
        }),
        json!({"type":"tool_delta","id":"t","name":"think","delta":"x"})
    );
    assert!(project(&Event::PlanProposalCancelled, Usage::default(), None).is_none());
}
