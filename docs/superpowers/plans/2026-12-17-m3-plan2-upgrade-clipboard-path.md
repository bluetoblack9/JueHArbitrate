# M3 Plan 2（M3.1）独立升级、剪贴板与 Windows 首次交互 PATH 提示

> **版本** r4 · 2026-12-17 · 分支 `feat/m3-plan2-upgrade-clipboard-path`
> **实施前基线** `main @ d9e3e37937349c8f59ede664e92da158e56fe94e`（PR #21，[Plan 1 归档](../../archive/m3-plan1-spike-foundation/README.md)）。Rust 1.90.0，edition 2024。
> **约束** [总纲 v2.9](../../seek-rust-rewrite-plan.md) §全局契约 1、4、5、7–14，[M3 r3](../../plans/m3-tui.md) M3.1、§3.1–3.3、§4、§7，[迁移映射](../../MIGRATION.md)、[CLI 审计](../../cli-source-audit.md)、[决策](../../DECISIONS.md) D01、D02、D05、D10、D18–D20、[状态规范](../../m2-state-schema.md) §1、§9.1。评审结论见 [Review Status](#review-status)。

## 0. 交付边界

本批交付能独立验收的升级服务、四个 CLI 升级 flag、启动清理和两个交互适配器。未配置发布仓库的开发版仍能编译和运行，显式升级给出明确错误，后台保持静默。用本地模拟发布服务验证已配置路径，不能把当前 Git 远端当作正式发布配置。

| 工作项 | 本批必须完成 | 下游接入 |
| --- | --- | --- |
| A1 | Task 1–3 的发布身份、版本、HTTP、校验、解包、实际自替换与恢复 | M6 选定并验证真实 Rust 发布仓库，正式流水线启用发布标志并按同一配置产出资产 |
| A2 | Task 4–5 的共享服务、24h 缓存和探测策略、真实 CLI 短路及启动清理 | Plan 4 消费升级提示，Plan 5 注入服务、启动探测、实现 `/upgrade` 及状态栏联动，复用本批端到端证据 |
| A3 | Task 6 的三平台图像和文本读取、超时与清理 | Plan 4 负责按键和空粘贴事件、先图后文、标记与 `@路径` 展开。Plan 5 接入宿主及手测 |
| A4 | Task 7 的 Windows 提示状态机、真实平台适配与替身验收 | Plan 5 在真实交互入口完成向导后调用一次。保留现有裸交互占位，避免启动失败时改写 PATH |

Plan 3 的技能蒸馏独立推进。此处不改其他 stub、M4 端口、M2 文件格式或发布流水线，不提前签收 M3 全阶段。

### 实施准备

- [ ] 从 [UPSTREAM-REFERENCE.txt](../../../UPSTREAM-REFERENCE.txt) 读取锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9`。路径优先读取 `UPSTREAM-REFERENCE.local.txt` 的 `local_reference`，否则用项目记录。下文上游锚点均相对此本地仓库，直接读锁定提交。仓库或该提交不可读时停止，要求开发者补齐路径或提交。禁止依赖网页或工作区浮动版本。
- [ ] 先读 [依赖图门禁](../../../tests/dependency_graph.rs) 与 [CI](../../../.github/workflows/ci.yml)。只允许 Rust 实现和 Rust 测试基础设施。依赖、build script、生成、CI、打包及运行均不得引入 Go 环境、源码或二进制，不执行或采集 Go 输出。无 Go 和本地 Seek 的干净 runner 必须能独立构建、验证。保留必要的非 Go 平台命令。
- [ ] 只用 `arbitrate`、`~/.arbitrate` 和项目 `.arbitrate`，保留 `SEEK_*` 与显式根覆盖。禁止探测旧目录或兼容、迁移旧配置、缓存和记录。保持 `assets/{webfrontend.html,LICENSE,NOTICE}` 与既有事件 fixture 原字节。
- [ ] 每个任务先按下列规格写失败用例，再实现并复跑。先做 Task 1，约定 Task 3 的同目录临时文件创建、关闭与清理接口后，Task 2、3 可并行，Task 4 汇合，Task 5 接入。Task 6、7 可并行，最后执行 Task 8。以下命令全部留到实施阶段。

## 1. 升级链路

### Task 1（A1）构建身份、版本和目标映射

**文件**　新增根 `RELEASE-CHANNEL.json`、`build.rs`、`src/upgrade/{mod,channel,version,asset}.rs`。更新 `src/lib.rs`、根 `Cargo.toml`、`Cargo.lock`。

- [ ] 根包在 `src/lib.rs` 公开 `upgrade` 模块，接入已有 workspace 的 `arbitrate-tui`、`flate2`（rust_backend）、`tar`、`zip`（仅 deflate，关闭默认特性）。复用已有 `sha2`、`reqwest`（rustls）、Tokio 和 serde。根包显式复用锁内 `tempfile` 和 `percent-encoding`，TUI 仅 Unix 声明锁内 `rustix` 的 `process` 特性用于有效 UID 查询。版本号解析与比较在 `version.rs` 内自写，不委托给 `semver::Version::cmp`（避免数值预发布排序偏离锁定 `version.go:97`）。只更新所需锁项，保持 9 包、版本、默认入口和依赖白名单，不让 core/state 引入网络、UI 或异步运行时。
- [ ] 逐字段采用 M3 §3.1 的 JSON，`schema_version=1`，`owner`、`repo` 均为空。由 `channel.rs` 用 `include_str!("../../RELEASE-CHANNEL.json")` 嵌入。校验版本、必填字段、合法仓库路径段、固定前缀、模板、平台映射和包内文件名。仓库名、所有者和文件名拒绝路径分隔符、点段及空白伪装，模板拒绝不合法的插值。先处理禁用源和配置错误，不能向默认仓库、运行时环境或上游回退。空字段表示未配置，大小写变体的 `whyiyhw/seek` 也硬拒绝。
- [ ] `build.rs` 跟踪 `ARBITRATE_RELEASE_BUILD` 和渠道文件变更，只有编译时精确值 `1` 才置 `IS_RELEASE_BUILD`。选用带 `rustc-check-cfg` 声明的项目 cfg 或编译期常量。普通 `--release` 不代表正式发布。不得在构建脚本联网、探测 Git、读取令牌或执行外部生成器。保留 `help::VERSION` 的 `arbitrate 0.1.0` 输出。
- [ ] 提取版本时清理首尾空白、可选的 `arbitrate `、横幅 ` · rev[+]` 后缀与单个 `v`。开发保护取“非正式构建”与“空、`dev`、`unknown`、`(devel)`、`0.0.0-` 开头”的并集。比较有效数字版本的主、次、补丁，忽略构建元数据，预发布低于同核正式版，两个预发布按锁定 `version.go` 的后缀字典序比较。开发标识低于有效发布。仅因编译标志被保护的正常数字版本仍参与比较。空缓存标签无更新。远端 tag 接受裸 SemVer 或带一个配置前缀的 SemVer，拒绝横幅、空值和畸形值。资产名保留版本的预发布与构建部分。
- [ ] 目标按运行目标 OS/架构映射，macOS → darwin，x86_64 → amd64，aarch64 → arm64。Linux 原生 GNU 构建也按 OS/架构选择 Linux musl 资产。`rust_triple` 是发布目标，完整六行与 §3.1 一致。拒绝未知组合。以去掉 `tag_prefix` 后的版本代入两个模板，逐字匹配唯一资产，禁止按子串或近似架构挑选。

| 发布平台 | 版本 `v1.2.3` 的精确归档名（两列独立测试） | 包内普通文件 |
| --- | --- | --- |
| darwin | `arbitrate_1.2.3_darwin_amd64.tar.gz`、`arbitrate_1.2.3_darwin_arm64.tar.gz` | `arbitrate` |
| linux | `arbitrate_1.2.3_linux_amd64.tar.gz`、`arbitrate_1.2.3_linux_arm64.tar.gz` | `arbitrate` |
| windows | `arbitrate_1.2.3_windows_amd64.zip`、`arbitrate_1.2.3_windows_arm64.zip` | `arbitrate.exe` |

**验收 U1**　`src/upgrade/` 单测覆盖上述六行目标、共同校验资产 `arbitrate_1.2.3_checksums.txt`、错产品/版本/后缀、重名、缺失与不支持平台。表驱动覆盖正式标志缺失、0、1，裸版本、两种横幅、开发串、`0.9.0 < 0.10.0`、`rc.10 < rc.2 < 正式版`、`rc.1 < rc.2 < 正式版` 和构建元数据相等。运行期设置同名环境变量不能改写已编译身份。

### Task 2（A1）发布元数据、认证、下载与校验

**文件**　`src/upgrade/{github,checksum}.rs`、模块内测试及 Rust 回环服务。发布响应是外部 wire 类型，勿将其直接用作缓存 DTO。

- [ ] 生产只对 `https://api.github.com` 的 `GET /repos/{owner}/{repo}/releases/latest` 请求最新正式发布。所有请求发送 `User-Agent: arbitrate-upgrader`，API 另带 `Accept: application/vnd.github+json` 和 `X-GitHub-Api-Version: 2022-11-28`。不手设 `Accept-Encoding: gzip`。解析 `tag_name`、`body`、`assets[].{name,browser_download_url,size}`，`body` 缺省或 null 视为空备注，`assets` 缺省或 null 视为空列表，忽略无关字段。仅检查版本时允许缺少资产列表。拒绝异常的草稿或预发布响应。200 解码，404 指明该仓库尚未发布，403 提示限流或认证，其他状态带至多 512 字节的脱敏摘要。资产只接受最终 2xx。
- [ ] 取去空白后的首个非空 `GITHUB_TOKEN`、`GH_TOKEN`。仅向配置仓库的 GitHub API 和可信同仓库发布下载入口发送 Bearer。API 不跟随跳转。初始资产 URL 必须匹配 `https://github.com/{owner}/{repo}/releases/download/{tag}/{精确资产名}`，逐项验证有效端口与路径段（允许单段合法百分号编码如 `%2B` 还原为 `+`，拒绝原始或编码后的 `/`、`\`、`.`、`..`、用户信息、路径混淆和其他源）。关闭自动重定向，逐跳处理相对 Location、循环和上限。仅允许下载跳至 HTTPS 分发地址，一旦离开可信仓库路径或跨源，后续各跳永久移除认证，禁止降级。错误和日志不输出凭证或带签名的 URL。测试端点只在测试构造器中接受回环地址、虚构令牌和无代理客户端。
- [ ] 复用客户端，按 `upgrade.go::withDefaults` 实值设置单次 HTTP 请求总预算 120 秒（含重定向和正文），响应头预算 30 秒，不能只设置读超时。以剩余预算包住送出请求至收到头部，流式读正文也受总期限和取消约束。启动探测另有 8 秒上限。无自动重试，用户可重新发起。
- [ ] 先取校验文件，按行处理，跳过空白、注释和无效行，单行上限 1 MiB。接受空白分隔、可选二进制标记 `*`、大小写十六进制。必须有完整目标文件名和 64 位十六进制 SHA-256，禁止通过 basename、截断或额外路径命中。无有效行、目标缺失或冲突时停止。
- [ ] 将归档流式写入 Task 3 提供的独占临时文件并同时计算 SHA-256，校验压缩包本身。声明 `size > 0` 时还要核对实收字节数。中断、截断、写入失败、摘要或大小不符均停止并清理，不能交给解包器。

**验收 U2**　回环服务记录请求顺序、路径和请求头，覆盖无令牌、优先级与空白、API 和两类下载认证、跨源第二监听器不收到令牌、跳转回源、同主机换仓库、非法初始地址、API 跳转、签名及令牌脱敏、404/403/其他状态、坏 JSON、超时、取消与断流。用可注入短预算或受控时钟验证超时。校验向量至少包含一组独立已知摘要，覆盖注释、星号、无效 hex、超长行、错名、摘要正确但声明大小错误。错误分支断言没有后继请求、替换或临时残留。

### Task 3（A1）同目录解包、替换与恢复

**文件**　`src/upgrade/{archive,replace}.rs`，按平台分隔文件操作，跨平台逻辑使用可注入的文件操作和临时目录。

- [ ] 从 `current_exe()` 解析真实目标，正常跟随符号链接，解析失败按上游保留原始可执行文件路径，定位失败报错。归档和候选文件均在目标父目录独占创建，保持路径为 `PathBuf`，不使用共享临时目录或跨卷复制。RAII 守卫清理本次创建的文件。阻塞文件操作和解压放到 `spawn_blocking` 或专用线程。
- [ ] 仅从已验证的文件读取 tar.gz 或可寻址 ZIP。只接受安全相对路径，按末段与渠道 `archive_binary` 逐字匹配非空普通文件，区分大小写，拒绝链接、目录、路径穿越、歧义条目和可执行文件兜底。忽略同包 README 等无关文件。禁止整包展开、按条目路径写盘或从本地改名后的文件名推导包内名称。以解压后实际字节数限制单个目标，最多读取 128 MiB + 1 字节来识别越界。校验读写、flush 和同步错误，Unix 候选设 `0755`，替换前关闭相关句柄。
- [ ] dry-run 也走下载、哈希、解包和大小检查，删除临时产物后返回。验收的“零修改”比较前后目标、备份、目录项和缓存。正式替换在工作线程真正提交前复查取消，开始改名后必须完成交接或回滚。调用方不得以丢弃 future 代替取消或让后台任务稍后覆盖目标。
- [ ] Unix 同目录原子 `rename`，Windows 先清理可移除的旧备份，再把当前文件改名为 `<完整文件名>.old`，最后安装候选。原件不存在时不能删除唯一的恢复副本。第一次改名失败保留原件，第二次失败恢复旧名，回滚也失败则保留 `.old` 并同时报告两次失败和恢复路径。成功后旧程序继续运行，Windows 遗留备份供后续启动清理。清理只针对当前目标的精确备份，失败不影响启动，Unix 无操作。
- [ ] 目标目录暂存或替换遇到权限错误时报告操作、目标路径与相应提权提示（Unix `sudo arbitrate -upgrade`，Windows 管理员 PowerShell）。其他 I/O 失败保留原因，避免误报权限。不要自动提权。

**验收 U3**　Rust 动态构造两种归档，覆盖根目录与安全子目录、空目标、绝对路径和 `..`、错误大小写、伪装为目标的链接、非目标可执行文件、缺失、损坏、重复、恰好 128 MiB、超限 1 字节及读写中断。大文件用流式重复数据构造。核验改名安装、软链、权限位、同目录临时文件及清理。替身逐点注入改名失败、回滚失败、清理失败和权限错误，核对每条分支的文件名与原件字节。实际运行中替换见 Task 8。

### Task 4（A2）共享服务与 24 小时启动检查

**文件**　`src/upgrade/{mod,checkcache}.rs`，复用 [Plan 1 端口](../../../crates/arbitrate-tui/src/ports.rs) 与 [原子写入](../../../crates/arbitrate-state/src/atomic.rs)。

- [ ] 根包的 `Upgrader` 实现 `arbitrate_tui::ports::UpgradeService`。阶段文档中的 `upgrade_port` 指该既有端口，不再定义第二套类型。保存不可变渠道、当前版本、构建身份、目标、客户端、可选缓存根与 `no_save` 策略。生产默认构造从嵌入配置取值，配置错误可向显式调用方报告，不能导致普通 CLI 启动失败。仅库内 `#[cfg(test)]` 构造器可切换为模拟渠道、时钟、HTTP、平台和临时程序路径。维持 `Send + Sync`、`BoxFuture` 和 `TuiOptions.upgrade`。
- [ ] `channel_configured` 仅对可用渠道为真。`is_dev_build` 采用 Task 1 并集。按下表实现 `check(cancel)` 与 `run(UpgradeRunOpts, cancel)`，映射既有 `UpgradeError`，所有显式请求均绕开启动缓存。通过渠道和 dev 门禁后，`run` 先定位当前程序，成功才发起检查。`check` 无需定位程序。
- [ ] 保持端口签名不变。根包在构造服务时可绑定一个 `Send + Sync` 的进度回调。仅 `run` 发出检查仓库、已最新（含远端原 tag）或已选资产、试运行通过或安装完成等事件，携带 Task 5 所需的大小和路径。CLI 回调顺序写 stderr，TUI 不绑定。不能从仅含 `current` 的 `AlreadyLatest` 猜测远端版本、二次请求或重复打印。

| 顺序 | 条件 | 可观察结果 |
| --- | --- | --- |
| 1 | 渠道空或禁用、配置无效 | 分别返回 `Unconfigured`、`ForbiddenChannel` 或配置错误，含 force 在内均零请求、零文件操作 |
| 2 | 已配置，`run` 处于 dev 且 `!allow_dev` | 含 dry-run 均返回 `DevBuildBlocked`，提示 CLI `-upgrade-force`。只读 `check` 不受覆写保护限制 |
| 3 | 元数据与版本 | `check` 仅请求元数据，返回 `None` 或 `ReleaseInfo { tag, version, notes }`。当前可比较版本不低于目标时 `run` 返回 `AlreadyLatest { current }`，不取资产。force 只解除 dev 保护，不能跳过有效版本比较或验证 |
| 4 | 存在更新 | `run` 按 Task 1–3 先校验再安装，返回 `DryRunVerified { from, to }` 或 `Upgraded { from, to }`。保留目标原 tag 用于显示，按阶段区分取消、网络、验证、权限及其他错误 |

- [ ] `load_check_cache`、`save_check_cache` 复用 `CheckCacheEntry`，磁盘 DTO 用 serde 独立映射。路径为 `Paths::root()/upgrade-check.json`，只含 `schema_version: 1`、`channel_owner`、`channel_repo`、`checked_at`（UTC Unix 秒 i64）、`latest_tag`（无更新为空）。保存时绑定当前渠道，拒绝串写，复用 `ensure_dir_0700` 和 `write_atomic_0600`。读操作不建目录。缺失、读取错误、损坏、未知版本、缺字段、旧时间格式、非法标签或渠道不一致均按缓存失效处理。不可自动导入历史文件。
- [ ] 提供可独立调用的异步 `Upgrader::probe_on_start`，由 Plan 5 从根宿主投递探测结果。非空 `SEEK_NO_UPGRADE_CHECK`（包括 `0`）、dev 或渠道不可用均静默跳过。同步缓存 I/O 放在阻塞线程。非零时间戳满足 `now.saturating_sub(checked_at) < 86400` 时命中，未来时钟算新鲜。命中时仅对仍较新的非空 tag 返回提示，无网络、无重写。 把缓存判定与探测提取为可注入只读检查闭包的共享策略 `CheckCache::probe_with`。生产传入 `check`，集成测试仅替换该闭包，保持 HTTP 与目标覆盖构造器仅库内可见。
- [ ] 缓存未命中时以 8 秒预算调用只读检查。有更新则返回 tag，否则无提示。按 `internal/tui/upgradecheck.go`，即使网络失败或超时也保存本次检查结束时间和空 tag 以节流。读写失败不打断启动或吞掉已取得的新版本提示。宿主主动取消时停止并等待收尾，取消不记作网络失败，不为其提交负缓存。`--no-save` 可读取或探测，策略层及保存入口均禁止写入。禁用自动探测不禁止显式命令。

**验收 U4**　通过真实服务的 `Arc<dyn UpgradeService>` 和离线替身验证所有端口。用临时时钟测 0、86399、86400、未来、版本追平、空 tag、新版本离线重放、换渠道、未知 schema、损坏后重新探测、网络错误与超时负缓存、保存失败、宿主取消不写负缓存与下次启动。验证进程重启读取和权限、原子写失败保留旧内容。断言请求次数、返回 tag、服务输出与目录快照，分别证明 `SEEK_NO_UPGRADE_CHECK=0` 跳过读写和网络、`--no-save` 允许探测但连直接保存也零写入。环境变量测试用注入或子进程隔离。

### Task 5（A2）CLI 短路与普通启动清理

**文件**　修改 `src/cli/mod.rs`，增加 `src/cli/upgrade.rs`，核对 `args.rs` 和 `help.rs`，更新 `tests/cli_scaffold.rs` 的三条过期 stub 预期，新增 `tests/cli_upgrade.rs`。

- [ ] 保持 `src/main.rs` 沙箱入口、预分发动词、帮助、解析错误、布尔赋值及首个位置参数终止规则。沿用四个既有字段，`dispatch` 返回携带选项的 `Dispatch::Upgrade`，在 `run_process` 已有的 current-thread runtime 内 await，不嵌套 runtime，不进入 provider、配置向导或会话初始化。
- [ ] 公开 `cli::upgrade::run_with_io`，参数包含解析后的升级请求、当前版本、`&dyn UpgradeService`、`CancelSignal` 和输出流，返回退出码。生产向 `Upgrader` 与 `run_with_io` 传入裸包版本 `env!("CARGO_PKG_VERSION")`（如 `"0.1.0"`），不传带品牌前缀的 `help::VERSION`（避免输出 `arbitrate is up to date (arbitrate 0.1.0)`）；`-version` 与 `Usage:` 仍保留 `help::VERSION`。生产与测试共用 flag 到请求的转换。进度回调与错误流共用 stderr，写入时短暂加锁，不能跨 await 持锁。根包提供可单独调用的发布保护判定和渠道缓存读写策略，供生产服务及集成测试共用，不暴露替换目标或网络地址覆写。
- [ ] 维持互斥检查 → `-version` → `-upgrade` / `-upgrade-dry-run` / `-upgrade-force` → `-upgrade-check` → `-install`。前三个升级开关任一为真即走 run，force 和 dry-run 可叠加。全部短路均绕过启动清理。剩余路径在主题校验和 `-list` 前执行一次 `cleanup_stale_old`，其余分发顺序不变。
- [ ] SIGINT、Unix SIGTERM、Windows Ctrl+C 通过 `CancelSource` 通知服务，等待任务清理并释放监听器。错误只加一次 `arbitrate:` 前缀，区分 `-upgrade` 与 `-upgrade-check`。调用结果通过可注入 stdout/stderr 检查，保留帮助与 `-version` 原有格式。

| 路径 | 输出与退出码 |
| --- | --- |
| `-upgrade-check` 成功 | 仅 stdout，已最新打印 `arbitrate is up to date (<当前版本>)`，有更新打印 `arbitrate update available: <当前版本> → <tag>` 并另起一行输出 ``Run `arbitrate -upgrade` to install.``，均为 0 |
| 升级、强制或试运行成功 | stdout 为空。stderr 依次显示正在检查的仓库、当前和目标版本、资产名与可读大小、安装路径及安装大小或 dry-run 已验证。已最新只报告检查及当前和最新版本。三类结果均为 0 |
| 显式升级或检查报错 | stderr 给出对应渠道、保护、网络、校验、权限或取消诊断，stdout 为空，退出 1。缺源不能提示用 force 绕过。解析错误仍为 2 |

**验收 U5**

- `tests/cli_upgrade.rs` 用 `CARGO_BIN_EXE_arbitrate` 在临时根和无 API key 下覆盖四 flag 的单双横线、false 赋值、组合优先级、错误主题、互斥、帮助与位置参数。默认空渠道精确断言 `arbitrate: -upgrade: upgrade channel is not configured\n`，检查分支将标签换为 `-upgrade-check`。断言退出 1、stdout 为空、无文件变更。仅在确定被更高优先级短路的组合中传入 `-install`。
- 同一集成目标用解析后的请求、替身服务和公共策略验证两种 check、三种 run、错误、中断、退出码、参数与输出流。直接验证 dev 保护、force 只豁免 dev、换渠道失效、禁用检查及无盘零写入。CLI 只用 `-upgrade-force`，`--force` 留给 TUI 子命令。
- `src/cli/upgrade.rs` 库内测试再用真实服务与回环发布走相同入口，核对进度顺序、仅一次元数据请求和实际流内容。大小以 1024 进位，B 整数、KB 一位、MB/GB 两位小数。验证当前高于目标时两版本均正确。Windows 临时副本的启动检查见 E2。复跑 `cli_contract`、`cli_scaffold`、`cli_install`，禁止只删旧断言。

## 2. 平台适配

### Task 6（A3）剪贴板图像与文本

**文件**　更新该 crate 的 `Cargo.toml`（依赖与锁项由 Task 1 统一处理），新增 `crates/arbitrate-tui/src/clipimage.rs` 并在该 crate 的 `lib.rs` 导出，新增 `crates/arbitrate-tui/tests/clipimage.rs`。复用 Tokio 进程、时间与 I/O 能力，不链接系统剪贴板库。

- [ ] 暴露 `grab(ctx, GrabOptions)`、`default_grab_command_for(os)`、`read_clipboard_text(ctx)`。上下文携带 `CancelSignal`，抓图成功返回 `PathBuf`。`GrabOptions` 支持命令 argv、普通缓存目录、`no_save` 标志、可选临时根 `temp_root: Option<PathBuf>`（默认 `std::env::temp_dir()`）和受保护目录列表 `protected_dirs: Vec<PathBuf>`，并提供给宿主复用的选项构造器（按 `SEEK_HOME`、`SEEK_SESSIONS_DIR`、`<canonical_project>/.arbitrate` 填充 `protected_dirs`），避免在 Rust 2024 并行测试中改进程环境变量。将 `SEEK_CLIPBOARD_IMAGE_CMD` 去首尾空白、按空白拆词，非空时优先于所有默认命令，输出路径作为最后一个独立参数，不拼 shell、不解释引号。环境只对指定子进程设置。

| 平台 | 默认图像协议 | 文本协议 |
| --- | --- | --- |
| macOS | `osascript -e` 固定脚本读取 PNGf，路径用独立 argv 传递 | `pbpaste` |
| Linux | 直接启动 `wl-paste --type image/png`，命令缺失才选 `xclip -selection clipboard -t image/png -o`，stdout 重定向到本次文件。已选命令无图或失败不再试另一图像命令 | `wl-paste --no-newline`，工具缺失用 `xclip -selection clipboard -o` |
| Windows | `powershell -NoProfile -NonInteractive -STA -Command` 后只有固定脚本，WinForms 取图并保存 PNG。目标路径只通过子进程 `SEEK_CLIPIMAGE_OUT` 传入，禁止拼入脚本或 argv | `powershell -NoProfile -NonInteractive -STA -Command` 固定脚本：`[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); $t = Get-Clipboard -Raw; if ($null -ne $t) { [Console]::Write($t) }`（无 UTF-8 BOM、无额外换行；空或仅图片时零输出退出 0） |

- [ ] 普通模式使用 `Paths::cache()/clipboard`，缓存根不可用时用系统临时目录中的应用专用子目录。`--no-save` 直接使用后者，忽略普通缓存目录参数，不先创建缓存。仅当使用应用专用临时目录（`--no-save` 或缓存根不可用回退）时校验 `protected_dirs` 重叠（普通模式写入 `Paths::cache()/clipboard` 位于 `SEEK_HOME` 内，不受此拦截）：对候选专用目录与各受保护目录均采用「最长已存在祖先规范化（`canonical_project_root`）+ 词法规范化后缀」并在 Windows 按 `pathop` 大小写折叠规则做双向包含比较（`candidate == p || candidate.starts_with(p) || p.starts_with(candidate)`），命中重叠时直接跳过抓图并按 `ErrNoImage` 降级，禁止创建或清理任何文件。目录安全性检查仅作用于应用专用叶目录（经 `symlink_metadata` 拒绝符号链接，Unix 校验 `MetadataExt::uid()` 等于当前有效 UID（`rustix::process::geteuid().as_raw()`，避免手写平台 ABI）且 `mode & 0o077 == 0`，不直接复用会跟随链接的 `ensure_dir_0700`），不误拒 `temp_root` 自身祖先上的系统符号链接（如 macOS `/var` → `/private/var`）。禁止扫描系统临时根。在创建本次文件前，只清理该目录下修改时间严格超过 24 小时的 `clip-*.png` 普通文件。清理失败不阻断此次抓取。
- [ ] 使用唯一 `clip-*.png` 名称，命令自行建文件时交付未占用的安全路径，直接重定向时独占创建。命令成功且产生非空普通文件才交给视觉路由，不在适配层做 OCR。失败、无输出、空文件、Linux 两工具均不可用、受保护目录重叠或内部 3 秒超时均按 `ErrNoImage` 降级；父 `CancelSignal` 取消返回独立的 `Cancelled` 错误（取消后直接返回，不创建目录、不启动子进程、不触发后续读取）；无平台实现且无覆盖返回 `ErrNoGrabber`。目录、路径分配错误保留原因。清除本次残留，保留成功的截图供后续提交。
- [ ] 抓图限时 3 秒，文本读取采用独立的 3 秒预算（Rust 平台命令的超时策略）。`read_clipboard_text` 与 `grab` 均须在 `timeout` / `cancel` 竞争期间并发排干子进程管道（禁止在 `select!` 内调用会移走 `Child` 所有权的 `wait_with_output` 或先 `wait` 后读导致大剪贴板死锁），中止时先关管道再 `kill().await` + `wait().await` 回收子进程后才清理本次文件，不阻塞 UI，禁止 stdout/stderr 泄漏。文本保留原始多行、尾部空白，不做输入标记、换行折叠或提交。Plan 4 对未取消的图像读取失败降级读文本，空内容或失败保持输入不变。

**验收 C1**　在模块单测注入命令执行器和时钟，任一宿主均可验证三平台协议（含 Windows 图像与文本 PowerShell 参数与 BOM-less `UTF8Encoding($false)` + `[Console]::Write` 形态断言）。集成测试从公开入口调用独立编译的 Rust 子进程替身命令（与 E2 同法用 `rustc` 编译小型 `std`-only 替身至缓存临时目录，跨三平台且无 libtest banner 污染）。覆盖 argv 覆写、未知平台、工具缺失与执行失败的区别，含空格、撇号及中文的 Windows 路径只出现在指定环境变量。Rust 子进程替身实测输出、空文件、写一半失败、内部超时与父取消区分、并发唯一路径、回收及管道隔离。注入时钟覆盖 24h 等值、新旧文件、无关文件、目录、链接、不可信/符号链接叶目录拒绝，以及通过 `temp_root`/`protected_dirs` 覆盖含未创建受保护目录与符号链接祖先的重叠零改动。另测多行中文文本、末尾换行、空输出及失败。无需桌面或访问真实剪贴板。

### Task 7（A4）首次交互 Windows PATH 提示

**文件**　`src/cli/{mod,pathprompt}.rs`、`tests/cli_pathprompt.rs`，参考 [显式安装](../../../src/cli/install.rs)、[配置](../../../crates/arbitrate-core/src/config.rs)、[pathop](../../../crates/arbitrate-core/src/pathop.rs)。只增加模块与可调用适配器。

- [ ] 实现 `maybe_windows_path_prompt`，在 `pub mod pathprompt` 公开与生产共享的 `will_use_tui(flags: &Flags, stdin_is_terminal: bool) -> bool` 与 `run_with` 供集成测试调用，并在 `src/cli/mod.rs` 抽取无副作用的公开路由判别器（如 `pub fn is_interactive_invocation(args: &[String], stdin_is_terminal: bool) -> bool`，与 `dispatch` 共用），使 `tests/cli_pathprompt.rs` 能直接验证真实 CLI 路由而非测试自填布尔值。`run_with` 注入平台、路由结果、TTY、`no_save`、配置路径、可执行目录、输入、stderr、取消与 PATH 后端。生产调用公开 `is_in_user_path`、`is_in_path`、`ensure_in_path`；测试复用 `WindowsBackend`、`pathop::path_contains_dir_windows` 及 `ensure_in_path_windows(dir, false, backend)`（不在非 Windows 宿主上误用区分大小写的 POSIX `is_in_path_with`）。不访问私有 `win::RealBackend`，保留 `-install` 的显式广播。
- [ ] 只有 Windows、实际交互路由、stdin TTY、非 `--no-save` 同时成立才读配置。`will_use_tui` 复用 `uses_headless` 并显式排除 `yolo && plan` 互斥、非法 `theme`（大小写无关非 `auto`/`dark`/`light`）、`rpc`、非空 `benchmark`、`dream`、`list`、`version`、`install` 及四个 `upgrade*` 开关（补齐 `uses_headless` 未覆盖的字段）；`is_interactive_invocation` 与 `dispatch` 共用纯路由分类，进一步排除帮助、`Flags::parse` 错误（`Help`/`Invalid`）、预分发动词、子命令及位置入口（`acp`/`goal`/`autopilot`），而 `--no-save` 本身仍属交互路由、由提示入口按无盘守卫跳过。Plan 5 在 `src/cli/headless.rs` 的向导成功后、provider/session 和 raw mode 前接入。重新 `config::load_from` 读取最新配置，缺文件用默认值，损坏、未知版本或已完成均静默跳过。不得用向导前的旧配置覆盖凭据。
- [ ] 参照安装入口解析当前程序目录，失败则跳过。严格按顺序先查用户 PATH（`Err` 警告返回、`Ok(true)` 直接静默保存标记，不提前查询进程 PATH），再查进程 PATH。缺失时向 stderr 输出使用 `arbitrate` 的 `[Y/n]` 提示并 flush。遵守 `pathprompt.go` 中扫描出错先返回的顺序，只有成功读到单个答复才继续，`y`、`yes` 大小写不敏感。确认后不广播，新增和已由其他操作加入均提示重启终端。只修改 `path_prompt_done`，通过 `config::save_to` 保存。

**验收 W1**　内存后端分别断言提示流、调用顺序、写用户和进程 PATH 次数、广播数及重新读入的配置。临时配置含向导写入的合成凭据。自动测试不得触及真实注册表或进程 PATH。

| 分支 | 期望 |
| --- | --- |
| 1. 路由不满足、已完成、目录不可取或配置读取失败 | 不提示、不写配置或 PATH，不修复未知配置 |
| 2. 用户或进程 PATH 已有 | 分别验证，静默保存完成标记，不重复加入 |
| 3. 均缺失且确认 | 写用户及进程 PATH，无广播，保存标记。并发已加入不重复，重启后不再询问 |
| 4. 拒绝或其他成功扫描的单个答复 | 不改 PATH，保存完成标记 |
| 5. 空行、EOF 未读到答复、多词导致扫描失败、读错或取消 | 不修改、不置标记，下次仍可询问。写入前复查取消 |
| 6. 后端或保存错误 | 用户 PATH 查询失败警告后返回，不置标记。确认后更新失败或部分成功给警告，仍保存标记，不回退已写用户 PATH。配置保存错误向调用方传播 |

复用 Plan 1 的 UNC 卷根与 Unicode 简单折叠比较用例，覆盖 `--no-save` 下原有配置字节不变和配置文件不存在两种状态。

## 3. 联合验收与追踪

### Task 8　实际替换、无盘边界与工作区门禁

- [ ] **E1 模拟发布**。在 `src/upgrade/tests.rs` 的 `#[cfg(test)]` 测试中用本机回环监听器、虚构 owner/repo、固定 tag、合成令牌、独立时钟和手工期望文件名构造 Release JSON、校验文件和压缩包。对六个目标逐一走真实选择、下载、校验及 dry-run。逐项注入缺资产、错摘要、错误包内名称与超限数据，执行非 dry-run 并断言目标原字节和备份不变、暂存清空。用同一已配置开发构建分别验证无 force 零请求、force + dry-run 成功、force 遇到相同或较低版本不下载。另测空源、禁用源、dev 保护和强制升级的拒绝路径，含 force 的每个校验失败都不能替换。用不同端口模拟认证跨源，记录请求并正确读取和关闭连接。严禁生产环境变量或隐藏 CLI flag 覆写渠道、API、目标文件或校验逻辑。
- [ ] **E2 原生替换**。将包含真实升级模块的 Rust 测试可执行文件复制到独立临时目录，用精确筛选的子进程测试作为旧版宿主，注入较低版本和模拟渠道，调用生产 `run` 替换运行中的自身，目标由子进程 `current_exe()` 取得。子测试标为 `#[ignore]`，只由常规 CI 必跑的父测试用 `--ignored --exact` 和完整模块名启动。执行前核对独立临时目录、父进程指定的副本路径和本次标识，不符立即退出。父测试检查标识和结果，防止筛选零用例也通过。新版为版本不同、真正可执行的原生 Rust fixture，可由 Cargo 测试用固定工具链编译独立的 `tests/support/upgrade_next.rs` 至临时目录，不新增产品入口。验证旧版运行标识、成功报告、目标字节、重新执行 `-version` 的 stdout 与退出码。禁止替换 Cargo 产物、已安装程序或测试父进程。Windows 等待旧进程退出后确认 `.old` 是原件。
- [ ] **E2 启动清理**。在 Windows 的 `tests/cli_upgrade.rs` 中另复制真实 `arbitrate` 到临时目录，放置同名 `.old` 与无关备份。`-version` 和显式升级短路保留备份，`-theme=invalid` 仅清理目标备份，再启动无备份也正常到达主题校验。两段合验替换与启动，原生替换在三平台 CI 均运行，不能以纯字节替身或交叉检查代替 Windows 实测。
- [ ] **E3 隔离与失败回归**。在根包集成测试中（复用 `tests/support::snapshot_tree`，同时覆盖 `arbitrate` 与 `arbitrate-tui`）于受保护的 `SEEK_HOME`、`SEEK_SESSIONS_DIR` 和项目 `.arbitrate` 均不存在、均有哨兵数据两种基线下验证 U4、C1、W1 的 `--no-save` 路径，逐项比较目录与文件字节。分别断言过期或缺失缓存经 `probe_with` 恰好调用一次模拟检查并返回更新（真实回环 HTTP 次数由 U4 验证）、截图成功且位于专用临时目录、符合其他提示条件时 PATH 后端调用为零，防止空跑误判。通过 `GrabOptions.temp_root` 隔离系统临时根，只允许本次抓图的专用临时目录变化。旧目录和旧格式用 Rust 合成负例证明不读取、不导入。分开核对显式升级使用的临时程序副本，不能把主动替换程序当作自动持久化。
- [ ] **E4 CI 门禁更新与交付记录**。同步更新 `.github/workflows/ci.yml` 的 `Verify static musl binary (Linux only)` 步骤，追加 musl 产物 `"$binary" -upgrade-dry-run` 冒烟断言（退出码 1、stdout 为空、stderr 精确匹配 `arbitrate: -upgrade: upgrade channel is not configured`）。下表仅给计划覆盖，实施时在评审记录之后补实际用例、平台、命令、结果与偏差。PR 前按 [AGENTS.md](../../../AGENTS.md) 更新迁移表和归档，补记 Plan 1 已签收（PR #21，`d9e3e37`）。阶段进度及延后汇总留 M3 收口。

### 行为覆盖表

| 本地 Seek 锚点或项目设计 | 任务与 Rust 验收 |
| --- | --- |
| `internal/upgrade/{version,asset}.go`，`upgrade_test.go` 的 IsDev、CompareSemver、UpToDate、PickAsset、ContainsToken，`docs/pitfalls.md` 的版本横幅条目 | U1、U4。按总纲 14 和 M3 §3.1/§4 使用独立源、编译身份和完整文件名，旧产品名、架构别名及宽松 token 命中转为拒绝场景 |
| `internal/upgrade/{github,checksum,upgrade}.go`，`upgrade_test.go` 的 ParseChecksums、GitHubTokenFromEnv、WithDefaults、Check、Run 系列 | U2、U4、U5、E1。覆盖检查、下载认证、早退、取消和不可信响应 |
| `internal/upgrade/{archive,replace,replace_windows}.go`，Extract 系列、`replace_test.go`，`docs/{guide-upgrade,pitfalls}.md` 的同目录与权限条目 | U3、E1、E2。按 M3 §3.1 固定包内名称，保留同目录、权限与恢复语义 |
| `internal/upgrade/checkcache{,_test}.go`，`internal/tui/upgradecheck{,_test}.go`，`commands.go` 的 cmdUpgrade 与 handleUpgradeDone | U4、E3。M3 §3.2 以渠道和 Unix 秒替代旧时间格式。Plan 5 负责命令、流中守卫、进度抑制、重启提示及角标消除 |
| `cmd/seek/main.go:1009–1040,3724–3764`，CLI 审计 §1、总纲 1 | U5、E2。保留分发顺序、信号、输出与退出码 |
| `internal/clipimage/clipimage{,_test}.go`、`e2e_{darwin,windows}_test.go`，`cmd/seek/main.go:2463–2480`，`internal/tui/{paste,imgpaste_test,update,update_key}.go`，`docs/guide-windows.md` | C1、E3。按 D05/D10 用平台命令和专用临时目录。以锁定版本的原生视觉链路为准，不引入历史 OCR 配置。按键归 Plan 4，真实桌面验收归 Plan 5 |
| `cmd/seek/pathprompt{,_test}.go`、`main.go:1103–1113`、`internal/pathop` 同包测试、`docs/pitfalls.md` 的广播延迟条目 | W1、E3。沿用 M3.0 路径判等，按 D10 增加无盘跳过，Plan 5 复核向导后接线 |

### 实施时运行的检查

升级服务与 CLI 的库内测试分别放在 `upgrade` 和 `cli::upgrade`，剪贴板私有命令测试放在 `clipimage`。各目标需核对用例数、退出状态及忽略原因。

```sh
cargo test --locked -p arbitrate --lib upgrade -- -q
cargo test --locked -p arbitrate --test cli_upgrade --test cli_scaffold --test cli_contract --test cli_install --test cli_pathprompt -- -q
cargo test --locked -p arbitrate-tui --lib clipimage -- -q
cargo test --locked -p arbitrate-tui --test clipimage --test contracts -- -q
cargo test --locked -p arbitrate-core --test pathop -- -q
cargo test --workspace --all-features --locked --test dependency_graph -- -q
cargo fmt --check --all
cargo check --workspace --locked
cargo clippy --workspace --locked -- -D warnings
cargo test --workspace --locked -- -q
```

最终实现 SHA 需通过 Linux、macOS、Windows 原生 CI。保留 Windows workspace 构建、Linux `cargo deny --workspace --locked check`、`x86_64-unknown-linux-musl` 检查和构建。对 `arbitrate`、`inline_spike` 均检查 `readelf` 无 `PT_INTERP` / `DT_NEEDED`，运行版本、Spike 冒烟与 E4 新增的默认渠道 musl `-upgrade-dry-run` 无网络未配置断言（成功试运行由 E1 验证）。三平台交互终端手测与整体验收留 Plan 5。

---

## Review Status

- 状态：**已通过（已冻结）**，2026-12-17
- 计划基线：`r4`，正文第 1–193 行（含行末 LF）SHA-256 `747b424a74d8fd729dfca02934c1e9b80b81989fdcdfe58e53609edc6fa9e1a3`。复核时还原任务勾选状态，排除分隔线、评审记录及后续追加的实施覆盖和结果。
- 本次阶段：依用户授权，按 [plan-review.md](../../workflows/plan-review.md) §6、§5 定向分析并再次增量评审。已核对 r3 原正文 SHA-256 `bc01964f2a1f2c1209610fed144f6ea4de278c565057e7f149660b6aa8fdf4db`。
- 常规预算：完整评审 2/3，首次增量评审 2/2
- 后续阶段及本次实际轮次：根因分析 1 次，再次增量评审 1/2。复核 Task 1、4、6、8 的依赖与测试边界，继承 r3 其他有效证据。
- 评审基线：总纲 v2.9、M3 r3 的 M3.1 及 §3–4、§7、文首契约与 Rust `main @ d9e3e37937349c8f59ede664e92da158e56fe94e`。按 `UPSTREAM-REFERENCE.local.txt` 核对锁定本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9`，相对源码和测试路径见行为覆盖表。
- 功能覆盖：§0 A1–A4 与 §3 行为覆盖表关联 Task 1–8、U1–U5、C1、W1、E1–E4。独立发布、存储隔离与平台命令差异依据总纲 14、M3 §4、D05、D10、D20。按键和宿主接线归 Plan 4–5，正式发布归 M6。
- 完整评审覆盖及复核：已完成。继承 `r2` 有效评审结论并独立静态复核全部 8 项任务、上游同包测试、Rust 既有接口（`ports.rs`、`src/cli/mod.rs`、`help.rs`、`pathop.rs`、`config.rs`、`atomic.rs`、`dependency_graph.rs`、`.github/workflows/ci.yml`）、零 Go 交付链与数据隔离。仅静态评审。
- 已解决 P0/P1：无 P0，以下 P1 已静态复核。
  - P1-01（继承自 r2）：现有 `ports.rs` 的 `AlreadyLatest` 缺远端 tag，Task 4–5 补进度事件，U5 核对一次请求、两版本及输出流。
  - P1-02（继承自 r2）：Task 4–7 区分公开策略、可注入入口与库内回环测试，U4/U5、C1、W1 有对应可见接口和定向命令。
  - P1-03（继承自 r2）：依据 `src/cli/mod.rs` 和本地 `cmd/seek/main.go`，Task 8 E2 核对副本身份、子进程执行证据和 Windows 清理前后状态。
  - P1-04（继承自 r2）：按 M3.1 与 D10 在 Task 6、8 补 force 成功与禁止降级、临时目录重叠保护、探测和抓图正例及三目录快照。
  - P1-05（Task 6、Task 8 E3）：`GrabOptions` 缺少 `temp_root` 与 `protected_dirs`、受保护目录重叠错误映射不清且 `ensure_dir_0700` 会跟随符号链接并缺少叶目录归属/权限校验。已在 Task 6 补齐 `GrabOptions` 字段、仅对应用专用临时目录执行最长已存在祖先规范化 + Windows 折叠双向重叠判定（映射 `ErrNoImage`）、叶目录 `symlink_metadata` + `geteuid()`/`mode & 0o077 == 0` 校验（不误拒 macOS `/var`）、独立 `Cancelled` 错误与并发排干管道回收，并在 C1/E3 明确 `rustc` 替身与根包 `tests/support::snapshot_tree`。
  - P1-06（Task 6）：Windows PowerShell 5.1 文本协议未固定 BOM-less UTF-8 与无追加换行，存在重定向管道静默插入 BOM/`\r\n` 风险。已在 Task 6 表与 C1 固定 `-NoProfile -NonInteractive -STA -Command` + `[System.Text.UTF8Encoding]::new($false)` + `[Console]::Write($t)` 形态及跨平台单测断言。
  - P1-07（Task 7）：`src/cli/mod.rs:122` 的 `uses_headless` 未覆盖 `rpc`/`benchmark`/`dream`/`list`/`version`/`install`/`upgrade*`，且 `dispatch` 私有带副作用。已在 Task 7 明确 `pathprompt::will_use_tui`、与 `dispatch` 共用的无副作用公开路由判别器 `is_interactive_invocation`、先查用户 PATH 再查进程 PATH 的短路顺序，以及测试适配器复用 `pathop::path_contains_dir_windows`。
  - P1-08（Task 8 E4、CI）：检查段落要求 musl 产物运行 `-upgrade-dry-run` 断言未配置，但 `.github/workflows/ci.yml:34-53` 未包含该步骤且未列为修改文件。已在 Task 8 E4 与检查段明确同步更新 `Verify static musl binary (Linux only)` 步骤并断言退出码 1、stdout 为空、stderr 精确匹配 `arbitrate: -upgrade: upgrade channel is not configured`。
  - P1-09（第 2 轮复核，Task 7）：`src/cli/mod.rs:64-103` 的 `dispatch` 还会在 `Flags::parse` 错误（`Help`/`Invalid`）、`yolo && plan` 互斥与非法 `--theme` 提前退出，且 L137 `run_with` 参数表遗漏 `no_save`。已在 Task 7 L137–138 补齐 `no_save` 与上述全部排除条件，确保 `will_use_tui`、`is_interactive_invocation` 与 `dispatch` 一一对应。
  - *附记（已同步收口 P2 边界）*：Task 1 明确 `version.rs` 自写比较不委托 `semver::Version::cmp` 并在 U1 增补 `rc.10 < rc.2`；Task 2 明确 `"assets": null` 与单段 `%2B` 解码；Task 5 明确生产向 `Upgrader`/`run_with_io` 传入裸版本 `env!("CARGO_PKG_VERSION")` 而非带前缀的 `help::VERSION`。
  - P1-10　E3 要求根包集成测试触发配置后的真实探测，但 Task 4 的模拟渠道仅库内可见。分离共享策略的模拟检查与 U4 真实 HTTP 断言，核对两者均经过同一缓存及无盘守卫。Task 1、6 同步以锁内 rustix 安全接口替代手写 UID 声明，权限规则不变。
- 未解决 P0/P1：无
- 延后 P2：无
- 最终开工结论：**具备开工条件**，用户已授权评审后进入实施。

## 实施覆盖与验证

### 行为覆盖记录

| 计划锚点 | 已实现位置与代表性 Rust 用例 |
| --- | --- |
| U1 渠道、版本与资产 | 根 `build.rs`、`RELEASE-CHANNEL.json` 和 `src/upgrade/{channel,version,asset}.rs`。见 `invalid_configuration_never_falls_back`、`channel_and_versions`、`release_identity_is_compiled_into_the_binary`、`all_six_archives_are_verified_without_installing` |
| U2 认证与内容校验 | `src/upgrade/{github,checksum}.rs`、`github/tests.rs`。见 `redirects_never_restore_an_asset_bearer_token`、`body_read_uses_remaining_request_budget`、`cancelling_during_archive_download_cleans_staging`、`handles_split_lines_and_limits_only_one_line`。跨源与回源请求均验证令牌缺席 |
| U3 归档与恢复 | `src/upgrade/{archive,replace}/tests.rs`。见 `enforces_limit_on_decompressed_bytes`、`rejects_zip_with_repeated_identical_central_directory_names`、`windows_rename_failure_preserves_recoverable_original`、`windows_preserves_backup_on_cleanup_failure_or_missing_target` |
| U4 服务与缓存 | `src/upgrade/{mod,checkcache,tests}.rs`。见 `startup_cache_recovers_and_explicit_check_ignores_it`、`probe_timeout_is_cached_but_parent_cancellation_is_not`、`unconfigured_and_forbidden_channels_never_probe`。由根包提供 `Upgrader::probe_on_start`，Plan 5 投递结果 |
| U5 CLI | `src/cli/{mod,upgrade}.rs`、`tests/{cli_upgrade,cli_scaffold}.rs`。见 `parsed_requests_forward_options_and_route_outputs`、`force_only_bypasses_development_build_protection`。真实服务与 CLI 输出联合用例 `check_and_run_use_one_release_request_and_separate_streams` 放在根库 `src/upgrade/tests.rs`，共用测试专用发布服务 |
| C1 剪贴板 | `crates/arbitrate-tui/{src,tests}/clipimage.rs`。见 `platform_commands_keep_output_paths_out_of_scripts`、`stale_cleanup_only_removes_matching_regular_files_older_than_a_day`、`parent_cancellation_reaps_child_and_removes_partial_output`、`no_save_rejects_overlap_with_missing_protected_directory`。平台协议及子进程使用替身 |
| W1 Windows PATH | `src/cli/pathprompt.rs`、`tests/cli_pathprompt.rs`。见 `path_prompt_uses_real_interactive_routes`、`only_a_successfully_scanned_reply_marks_done`、`path_failures_warn_and_keep_any_committed_user_write`。仅通过注入后端模拟用户与进程 PATH，真实启动调用留 Plan 5 |
| E1–E4 | `forced_run_cannot_skip_verification` 与六目标模拟发布覆盖失败保全。父用例 `native_upgrade_replaces_only_running_temporary_copy` 运行独立子测试，检查重新执行后的版本。Windows 另有 `normal_startup_cleans_only_its_backup_after_short_circuits`。三目录快照见 `no_save_probes_and_captures_without_changing_protected_trees`。Linux musl 试运行门禁见 `.github/workflows/ci.yml` |

渠道默认关闭，正式发布配置归 M6。桌面剪贴板和首次交互接线沿用 §0 的阶段划分。

### 本地验证（macOS，aarch64-apple-darwin）

- `cargo fmt --check --all`、`cargo check --workspace --locked`、`cargo clippy --workspace --locked -- -D warnings` 通过。全特性依赖图 9 项通过。
- CLI 五个集成目标 33 项、核心 pathop 22 项、剪贴板单测与集成测试各 7 项、TUI contracts 1 项通过。发布构建标志未设置、设为 0 及 1 分别编译并通过身份测试。
- `cargo test --workspace --locked -- -q` 在允许回环监听的环境中最终通过，1,411 项通过，7 项标记忽略。其中原生升级子用例由必跑父用例单独启动并校验结果，另 6 项为既有忽略项。早先一次全量运行中 `bgjob` 两例失败，单独复跑与最终全量均通过，原因未确定，未改该模块。
- Windows 的文件替换、Linux 静态链接和三平台原生结果按实现提交的 CI 单独登记。未对真实用户 PATH、剪贴板或已安装程序做修改。
