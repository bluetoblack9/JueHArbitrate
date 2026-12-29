# Webhook 与飞书推送

在 Arbitrate 用户根目录的 `config.json` 加入 `push_webhooks`。默认路径是 `~/.arbitrate/config.json`，Windows 是 `%USERPROFILE%\.arbitrate\config.json`。已经配置了 `SEEK_HOME` 时使用该目录。下面的片段可和现有配置合并。

```json
{
  "schema_version": 1,
  "push_webhooks": [
    {
      "url": "https://notify.example.invalid/arbitrate",
      "format": "ntfy",
      "events": ["cron.failed", "cron.killed", "autopilot.failed"]
    }
  ]
}
```

事件名精确匹配。省略 `events` 或设置为空数组均订阅全部事件。

| 来源 | 事件 |
| --- | --- |
| 周期与手动运行 | `cron.completed`、`cron.failed`、`cron.killed` |
| 文件触发 | `trigger.completed`、`trigger.failed`、`trigger.killed` |
| 交互会话 | `session.completed`。由 `session_notify_seconds` 控制，默认至少 60 秒，`0` 禁用。Esc 取消的轮次抑制推送。 |
| Goal | `goal.completed`、`goal.stopped` |
| Autopilot | `autopilot.completed`、`autopilot.failed` |

调度提醒的桌面策略 `--notify` 与 Webhook 事件筛选独立。定时 goal 或 autopilot 可能既产生报告事件，也产生该次 cron 执行事件。推送失败产生诊断，任务结果和已写运行记录照常保留。HTTP(S) 目标可使用回环或局域网地址。

## HTTP 目标与自定义模板

- `raw` 是默认格式，以 JSON 发送 `event`、`title`、`body`。
- `ntfy` 以纯文本发送正文，标题和事件使用 `Title`、`Tags`。
- `slack` 的 `text` 为标题和正文，`discord` 对应 `content`。
- `template` 发送自定义 JSON。将 `{{title}}`、`{{body}}`、`{{event}}` 放在 JSON 字符串值里，替换时会对字符串内容做 JSON 转义。

```json
{
  "url": "https://hooks.example.invalid/custom",
  "format": "template",
  "template": "{\"subject\":\"{{title}}\",\"message\":\"{{body}}\",\"category\":\"{{event}}\"}",
  "events": ["cron.completed", "session.completed"]
}
```

## 飞书 IM 机器人

在飞书开放平台为自建应用启用机器人，授予 `im:message:send_as_bot` 权限并发布应用。确认机器人可以向目标群或用户发送消息，再填写应用 ID、密钥与接收者。

```json
{
  "format": "feishu",
  "app_id": "cli_example",
  "app_secret": "replace-with-your-app-secret",
  "receive_id": "oc_example",
  "receive_id_type": "chat_id",
  "events": ["cron.failed", "goal.stopped"]
}
```

`receive_id_type` 默认 `chat_id`，另支持 `open_id`、`user_id`、`union_id`、`email`。Arbitrate 通过飞书开放平台获取租户访问令牌并发送文本消息。

## 检查与发送测试

```sh
arbitrate cron config check
arbitrate cron config check --probe
```

第一条离线检查格式和 HTTP(S) URL。第二条对通过离线检查的所有目标发送一条真实测试消息，绕过事件筛选，并验证模板和飞书发送所需字段。失败行在 stdout 逐条报告，任何失败使命令以状态 1 退出。

Webhook 地址可能自带令牌，应用密钥也保存在配置中。通过文件权限或 Windows ACL 限制访问，例如在 Unix 使用 `chmod 600 ~/.arbitrate/config.json`。分享配置前移除密钥、含令牌的 URL 和接收者标识。推送正文会发送到配置的目标，选择目标时应考虑任务内容的敏感性。
