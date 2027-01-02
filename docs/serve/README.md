# 运行 arbitrate serve

示例单元以当前用户运行 `arbitrate serve --frontend=web`。Web 默认监听 `127.0.0.1:8790`。serve 调用已绑定项目时复用启动服务的同一份程序，路径可包含空格，也可使用自定义文件名。

部署时请指定非零端口。若设置 `--listen=localhost:0`，系统会分配临时端口，启动日志中的 URL 仍显示 `:0`，无法直接用于访问。

## macOS

在图形登录会话中运行，无需 `sudo`。将支持 `serve` 的 arbitrate 放在 `~/.local/bin/arbitrate`，再从仓库根目录执行。

```sh
scripts/install-serve.sh install --dry-run
scripts/install-serve.sh install
scripts/install-serve.sh status
```

无参数时也会安装。可用 `SEEK_BIN` 和 `SEEK_LOG` 分别指定二进制和日志的绝对路径。默认日志为 `~/Library/Logs/arbitrate-serve.log`，标准输出和标准错误合写。安装脚本会先探测版本、渲染并校验 [launchd 模板](../../deploy/arbitrate-serve.plist)，再准备权限为 `0600` 的私有日志并加载 `~/Library/LaunchAgents/com.bluetoblack9.arbitrate-serve.plist`。[渲染示例](arbitrate-serve.plist)可供核对。重新执行安装会先卸载旧服务，再加载新单元。

```sh
scripts/install-serve.sh uninstall --dry-run
scripts/install-serve.sh uninstall
```

卸载会停止并移除用户服务，保留日志。安装和卸载预演只显示计划的动作，安装预演还会输出校验后的单元。

## Linux

将二进制放在 `~/.local/bin/arbitrate`，再从仓库根目录安装 [systemd 用户单元](arbitrate-serve.service)。如需使用其他路径，请先调整单元的 `ExecStart`。

```sh
mkdir -p ~/.config/systemd/user
cp docs/serve/arbitrate-serve.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now arbitrate-serve.service
systemctl --user status arbitrate-serve.service
```

用 `systemctl --user stop arbitrate-serve.service` 停止，或用 `systemctl --user restart arbitrate-serve.service` 重启。用 `systemctl --user disable --now arbitrate-serve.service` 停止并取消随用户管理器启动。

## 停机与故障排查

两个服务管理器都会用 SIGTERM 请求停止，给服务 30 秒退出。serve 的排空和处理器收尾预算合计最多 20 秒。正常排空退出 0，排空未完成或其他运行错误退出 1，配置、装配或全部前端退出等失败退出 2。

launchd 在 job 保持加载时会重新启动退出的进程，包括退出码 0，启动间隔受 10 秒节流。systemd 仅在失败时重启，示例单元配置等待 5 秒。通过服务管理器发起停止可防止自动重启。

判断就绪时，在本次启动日志中确认 `web: up:`，再用浏览器打开首页并验证实际 HTTP 响应。若出现 `frontend web down`，检查端口占用和令牌文件是否可读、有效。组合启动 Web 与 Voice 时，即使 Web 监听或读取令牌失败，Voice 也会继续等待。这时进程仍存活，日志也曾显示 `plane up`，但网页和语音均无法使用。修复后需重启服务。

macOS 用安装脚本的 `status` 查询是否已加载，再从日志读取启动诊断。Linux 用 `systemctl --user status arbitrate-serve.service` 和 `journalctl --user -u arbitrate-serve.service`。反复退出时，检查 `arbitrate serve --help`、用户配置中的 `serve` 段、监听地址和端口占用。绑定成功但模型无法应答时，检查服务进程能否取得该 provider 的凭据。用户服务由服务管理器启动，应通过受保护的用户服务环境提供所需凭据。

## 访问与权限

- 本机访问使用日志中标有 `web: up:` 的启动 URL。令牌文件默认是 `~/.arbitrate/serve/web.token`。若服务显式配置了 `SEEK_HOME`，则对应文件位于该根目录的 `serve/web.token`。令牌文件和启动日志都按凭据保护，文件保留 `0600` 权限，Linux 则限制 journal 的读取权限。分享诊断前删除令牌和完整启动 URL，日志归档也须限制权限。
- 若需直接从 tailnet 访问，可将 `serve.web_addr` 或命令的 `--listen` 设置为本机的 tailnet IPv4 地址加端口（`100.64.0.0/10`）。监听范围也允许本机回环（`localhost`、`127.0.0.0/8`、`::1`）。用 tailnet 访问控制限制可连接的设备，并继续使用 Web 令牌鉴权。
- 要使用语音，在同一启动命令加入 `--frontend=voice`，例如 `arbitrate serve --frontend=web --frontend=voice`。麦克风需要浏览器安全上下文。本机可使用 `http://localhost:8790`，远程应提供 HTTPS 并验证代理与 Web 的 Host 和同源校验兼容。也可将远程服务的回环端口通过 SSH 转发到浏览器所在设备，再使用该设备的 localhost。直接访问明文 tailnet IP 可以使用文字，但浏览器通常不会授权麦克风。
- 语音与 Web 文本是各自独立的会话绑定。用语音通道发送 `/bind` 为语音指定项目，并核对转写回显。语音转写使用 `DEEPSEEK_API_KEY` 调用 DeepSeek ASR，按服务端识别的音频时长向上取整到秒计费。请通过对应账户核对用量与价格。
