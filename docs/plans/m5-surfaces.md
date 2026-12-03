# M5 — 表面（rpc / acp / serve）+ dream / benchmark / keyscli

> 状态：**占位概要**。详细工作拆分在本阶段开工前编写。
> 上级文档：[seek-rust-rewrite-plan.md](../seek-rust-rewrite-plan.md)（全局契约隐含包含）。前置：M2（serve/acp 驱动 agent）；M4 完成后功能最全。

## 阶段概述

移植其余入口表面与运维功能 ~7.2k 行：rpc(1.8k，JSON-RPC 2.0 over stdio) + acp(535，Zed/Agent Client Protocol) + controlplane(4.4k，serve 浏览器控制面) + servecli + keyscli + dream（soul 提炼）+ benchmark（self-hosting/fim-patch）。

**核心约束**：webfrontend.html **原样嵌入**（include_str!，零构建）；SSE 流式 + token auth；**仅 loopback + CGNAT 100.64.0.0/10，0.0.0.0 拒绝**；Frontend port（feishu/voice/speaker）；serve 退出码 0/1/2 契约；ACP unattended：dispatcher cwd 锚定所有工具、SEEK_ACP_YOLO=1 自动批准本地动作但 **push/PR 保持阻断**；dream soul ~500 token 上限 + 用户审阅；keyscli 校验错误 exit 2。

## 范围包

rpc · acp · controlplane（含 feishu/voice/speaker 子模块）· servecli · keyscli · cmd/seek dream/benchmark 路径

阶段边界：**M5 开工前必须从冻结 webfrontend.html 静态提取客户端契约清单**，覆盖 HTTP 路径/方法/查询与认证、请求/响应 JSON、SSE 事件名/数据及页面调用的 RPC 方法。Rust serve 按清单提供接口 DTO，适配 Rust 原生 session/state；不因此沿用 Go 磁盘格式。冻结页面暂保留原品牌，协议标识保持原样。dream 的模型推理编排在 agent，本阶段负责 CLI、审阅与 soul 存储接线，state 只提供存储能力。

## 阶段末交付物

五入口齐全（CLI/TUI/serve/ACP/RPC）；原样 web 前端对 `arbitrate serve` 跑通；dream/benchmark 可用。

## 验收概要

- 直接重写 Rust rpc/acp/serve 单元/集成测试，Rust mock 客户端验证协议与错误路径；不执行 Go 测试或参照二进制
- Rust HTTP/SSE/RPC 集成测试按冻结前端契约清单断言端点、事件与 JSON 字段，覆盖相对 URL、会话/子代理与认证错误路径；静态参考上游 web-stream/web-sessions 场景，脚本原件仅作参考归档
- web 会话列表/导出、ACP resume 等只操作 Rust 创建的 session/资产，不以旧 Go 数据作为测试输入
- Zed 手测 ACP；web 前端浏览器手测清单（docs/serve/）为必需验收，浏览器自动化仅作可选增强且仍使用 Rust 测试入口；Rust 测试验证 loopback/CGNAT 允许绑定、0.0.0.0 拒绝绑定

## 关键风险

controlplane 体量（4.4k）与 Frontend port 抽象；SSE 断线/排空语义；ACP 协议细节。对策：Rust 单元/集成/黑盒测试分层验证与浏览器手测。
