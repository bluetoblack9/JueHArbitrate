# 定时任务与系统调度

`arbitrate cron` 调度定时提示词、模型唤醒和外部文件触发。系统调度器每分钟运行一次 `arbitrate cron tick`，每次扫描结束后进程退出。普通启动也尝试一次 tick。用 `-no-cron-tick` 关闭该启动行为。ACP、autopilot 和 `--no-save` 跳过启动 tick。

## 注册和查看任务

```sh
arbitrate cron create --name weekday-review --at '0 9 * * 1-5' \
  --cwd "$HOME/work/myproject" '检查待处理的拉取请求并简要汇报'
arbitrate cron list
arbitrate cron list --json
arbitrate cron run --timeout 10m weekday-review
arbitrate cron delete weekday-review
```

普通任务默认开启 yolo，工作目录默认为运行用户的 home。用 `--no-yolo` 关闭普通任务的 yolo，用 `--cwd` 指向所需项目。将 flag 放在提示词前，提示词以横线开头时可用 `--` 分隔。创建同名任务时可用 `--force` 更新定义并保留运行历史。用 `--max-runs N` 设置运行次数上限，失败和超时也计次。桌面通知可用 `--notify always|on_failure|never` 选择。创建时可选 `--goal` 或 `--autopilot`，各自将提示词用作对应入口的条件或目标。

- `@every 5m` 表示固定间隔，最短一分钟。别名 `@hourly`、`@daily`、`@midnight`、`@weekly` 分别表示 1、24、24、168 小时间隔。从注册时间起算。固定 UTC 的每日时间可用 `0 9 * * *` 表示。
- 五字段表达式按 UTC 求值，依次为分钟、小时、月中日期、月份、星期。月中日期与星期同时满足才触发。星期用 `0` 至 `6`，周日是 `0`。支持逗号列表、范围、步长和月份、星期的三字母英文缩写。
- `cron run` 立即执行，`--timeout` 默认 30 分钟。执行完成后查看本次状态，或从 `cron list` 和运行记录查看结果。
- `cron tick` 空闲或遇到另一 tick 持锁时保持安静。加 `--verbose` 查看原因。手动运行和 tick 共用单任务锁。即使没有到期的周期任务，tick 也处理外部触发和清理。

## 每分钟运行 tick

从仓库根目录使用下列模板。用运行任务的用户安装，并采用该用户能访问的二进制绝对路径。同一个用户和数据根应同时用于注册任务和运行 tick。默认数据根为 `~/.arbitrate`，Windows 为 `%USERPROFILE%\.arbitrate`。需要独立数据根时，应在调度进程启动前为对应用户配置绝对 `SEEK_HOME`。

### macOS LaunchAgent

复制 [LaunchAgent 模板](../templates/cron/com.arbitrate.cron.plist) 到用户目录，并将 `@ARBITRATE_EXE@` 换成实际绝对路径。第一个 `ProgramArguments` 是完整路径，含空格也放在同一个 `<string>` 中。路径内的 `&`、`<` 和 `>` 写为 `&amp;`、`&lt;` 和 `&gt;`。三个参数项依次为二进制路径、`cron`、`tick`。

```sh
mkdir -p "$HOME/Library/LaunchAgents"
cp templates/cron/com.arbitrate.cron.plist "$HOME/Library/LaunchAgents/"
# 编辑 plist 中的绝对路径，再校验和加载。
plutil -lint "$HOME/Library/LaunchAgents/com.arbitrate.cron.plist"
launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.arbitrate.cron.plist"
launchctl print "gui/$(id -u)/com.arbitrate.cron"
launchctl kickstart "gui/$(id -u)/com.arbitrate.cron"
```

任务在该用户的 GUI 登录域启动，加载时运行一次，随后每 60 秒调度一次。可在加载前给 plist 增加 `StandardOutPath`、`StandardErrorPath`，指向该用户可写的绝对日志路径。卸载并移除配置文件时，先执行 `launchctl bootout "gui/$(id -u)/com.arbitrate.cron"`，再删除上面复制的 plist。

### Linux systemd 用户定时器

复制 [service](../templates/cron/arbitrate-cron.service) 和 [timer](../templates/cron/arbitrate-cron.timer) 到用户单元目录。service 的 `ExecStart` 格式为 `"/absolute/path/to/arbitrate" cron tick`。保留路径的双引号。路径内的反斜杠、引号、百分号和美元符号分别写成 `\\`、`\"`、`%%`、`$$`，由 systemd 解析。

```sh
mkdir -p "$HOME/.config/systemd/user"
cp templates/cron/arbitrate-cron.service templates/cron/arbitrate-cron.timer \
  "$HOME/.config/systemd/user/"
# 编辑 service 中的绝对路径，再加载和启用。
systemctl --user daemon-reload
systemctl --user enable --now arbitrate-cron.timer
systemctl --user list-timers arbitrate-cron.timer
systemctl --user start arbitrate-cron.service
journalctl --user -u arbitrate-cron.service
```

timer 在用户 systemd 环境内启动 oneshot service，按 `OnBootSec=1min` 和 `OnUnitActiveSec=1min` 调度。先用 `systemctl --user disable --now arbitrate-cron.timer` 停用，再删除复制的两个单元文件并运行 `systemctl --user daemon-reload`。

### Windows Task Scheduler

在 PowerShell 下使用 [任务注册模板](../templates/cron/register-arbitrate-cron.ps1)。它将二进制路径与 `cron tick` 作为两个操作字段传给 Task Scheduler，路径可包含空格。模板在当前登录用户上下文内以普通权限执行，每分钟重复一次。同名任务需要先停用和移除，再重新注册。

```powershell
$task = 'arbitrate cron tick'
.\templates\cron\register-arbitrate-cron.ps1 -ArbitrateExe 'C:\Program Files\Arbitrate\arbitrate.exe' -TaskName $task
Get-ScheduledTask -TaskName $task
Start-ScheduledTask -TaskName $task
Get-ScheduledTaskInfo -TaskName $task
```

用任务计划程序的历史记录和下方的 Arbitrate 运行记录核对结果。停用用 `Disable-ScheduledTask -TaskName $task`，删除该项用 `Unregister-ScheduledTask -TaskName $task`。

## 子进程环境和运行记录

系统调度器提供自己的环境，交互 shell 的启动文件只对该 shell 生效。在 `~/.arbitrate/cron/env` 或 `%USERPROFILE%\.arbitrate\cron\env` 为子进程提供所需变量。默认根之外使用 `SEEK_HOME/cron/env`。可用的变量取决于任务的提供方和工具，以下是只有占位值的示例。

```dotenv
# 每行一个 KEY=VALUE，可使用空行或整行注释
DEEPSEEK_API_KEY=replace-with-your-key
PATH=/usr/local/bin:/usr/bin:/bin
```

配置文件中的值覆盖调度进程环境，重复键以后出现的一项为准。可用成对的单引号或双引号包住值，变量引用和波浪号按字面处理。路径中的值请按平台填写。语法或读取错误会让子进程启动失败，可用 `arbitrate cron run <name>` 查看错误。通过文件权限或 Windows ACL 将含密钥的文件限定为运行用户可读。

周期任务在 `cron/jobs.jsonl`，已创建的运行记录在 `cron/runs/<run_id>.jsonl`。macOS 桌面通知经 Notification Center，Linux 通过图形会话的 `notify-send`。Windows 桌面通知为空操作，可用列表、运行记录或 [Webhook](guide-webhooks.md) 查看结果。停用系统调度项会保留 Arbitrate 数据。确认已完成在途任务并备份需要的记录后，才单独清理 cron 数据目录。

## 外部文件触发

将下面的 JSON 写到 `~/.arbitrate/cron/triggers/ci-1234.json`。将时间填为触发发生时的 RFC 3339 时间，按需要设置项目的绝对路径。

```json
{
  "trigger_id": "ci-1234",
  "prompt": "检查本项目刚结束的 CI，整理失败原因。",
  "project_root": "/home/example/work/myproject",
  "created_at": "2026-12-28T08:00:00Z",
  "ttl_minutes": 60
}
```

`trigger_id` 与 `prompt` 必填。`created_at` 配合正数 `ttl_minutes` 设置有效期。tick 对至少静置一秒的文件做检查，合法文件消费后删除，过期文件删除，格式错误文件移至 `triggers/.malformed/`。建议生产者先写临时文件，再重命名为 `.json`。外部请求按单次任务执行，状态由运行记录和可选推送提供。
