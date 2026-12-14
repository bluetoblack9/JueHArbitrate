//! Prepare provider-specific copies without mutating the transcript.
use crate::AgentConfig;
use arbitrate_core::types::{Message, Usage};
use arbitrate_deepseek::wire;
use arbitrate_llm as llm;
use arbitrate_tools::callbacks::ToolSpec;

pub(crate) fn usage(turn: &llm::TurnDone) -> Usage {
    let hit = turn.cached_input_tokens.min(turn.input_tokens);
    Usage {
        prompt_tokens: turn.input_tokens,
        completion_tokens: turn.output_tokens,
        total_tokens: turn.input_tokens.saturating_add(turn.output_tokens),
        prompt_cache_hit_tokens: hit,
        prompt_cache_miss_tokens: turn.input_tokens.saturating_sub(hit),
    }
}
fn generic_message(m: &Message) -> llm::Message {
    let mut content = m.content.clone();
    if !m.images.is_empty() {
        content.push_str(&format!(
            "\n\n[image: {} 张图片未透传 — 当前 provider 不支持图片输入]",
            m.images.len()
        ));
    }
    if !m.files.is_empty() {
        content.push_str(&format!(
            "\n\n[file: {} 个文档未透传 — 当前 provider 不支持文件输入]",
            m.files.len()
        ));
    }
    llm::Message {
        role: m.role.clone(),
        content,
        tool_name: m.name.clone(),
        tool_call_id: m.tool_call_id.clone(),
        tool_calls: m
            .tool_calls
            .iter()
            .map(|c| llm::ToolCall {
                id: c.id.clone(),
                name: c.name.clone(),
                arguments: c.arguments.clone(),
            })
            .collect(),
    }
}
impl AgentConfig {
    fn specs(&self) -> &[ToolSpec] {
        self.tools
            .as_ref()
            .map_or(&[], |t| t.tools.registry().wire())
    }
    pub(crate) fn generic_request(
        &self,
        messages: &[Message],
        with_tools: bool,
    ) -> llm::ChatRequest {
        llm::ChatRequest {
            model: self.model.clone(),
            max_tokens: self.token_limit(),
            session_id: self
                .session_id
                .as_ref()
                .map(|read| read())
                .unwrap_or_default(),
            messages: messages.iter().map(generic_message).collect(),
            tools: if with_tools {
                self.specs()
                    .iter()
                    .map(|t| llm::ToolDef {
                        name: t.name.clone(),
                        description: t.description.clone(),
                        schema: t.schema.clone(),
                    })
                    .collect()
            } else {
                vec![]
            },
        }
    }
    pub(crate) fn deep_request(&self, messages: Vec<Message>) -> wire::ChatRequest {
        wire::ChatRequest {
            model: self.model.clone(),
            max_tokens: self.token_limit(),
            messages,
            tools: self
                .specs()
                .iter()
                .map(|t| wire::Tool {
                    kind: "function".into(),
                    function: wire::ToolFunction {
                        name: t.name.clone(),
                        description: t.description.clone(),
                        parameters: Some(t.schema.clone()),
                    },
                })
                .collect(),
            thinking: (wire::should_enable_thinking(&self.model) || !self.effort.is_empty()).then(
                || wire::ThinkingMode {
                    kind: "enabled".into(),
                },
            ),
            reasoning_effort: self.effort.clone(),
            safety_check: (!self.safety_level.is_empty()).then(|| wire::SafetyCheck {
                level: self.safety_level.clone(),
            }),
            ..Default::default()
        }
    }
}
