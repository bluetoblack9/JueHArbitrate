# M4 Plan 1 — Git 工作树管理

> 目标是在 Rust 中完成独立工作树的创建、发现、退出、救援和回收，打通两个内置工具、启动清理、`arbitrate worktree` 和 TUI `/worktrees`。同一项目的下一次启动可以发现保留的工作树，任何无法证明安全的清理都应留下可恢复现场。

## 1. 范围与前置

- 依据[总纲](../../seek-rust-rewrite-plan.md)全局约束 1–14、[M4 §2–4](../../plans/m4-orchestration.md)、[迁移表](../../MIGRATION.md)、[CLI 审计](../../cli-source-audit.md)、[决策](../../DECISIONS.md) D01/D02/D05/D08/D10/D11/D13/D15 和 [Schema §9.1](../../m2-state-schema.md)。本计划覆盖 M4 表中第 1 行。M3 真实终端手测继续按[原清单](../../deferred.md)延期。
- 执行前核对本地 `UPSTREAM-REFERENCE.local.txt`，未覆盖时用[仓库记录](../../../UPSTREAM-REFERENCE.txt)。必须能在本地读取 Seek 锁定提交 `cb27b90d2979f5f840526100b28ade586d034df9` 的对应文件。缺仓库、缺版本或无法确认时停止并要求补齐。下文上游源码均相对该提交，仅作静态核对。测试预期从契约推导。
- 产品、构建脚本、依赖链、CI、测试和安装运行路径均不引入 Go 代码、模块、工具链或产物。仅调用本地 Git，无 shell 拼接。保留冻结 Web、LICENSE、NOTICE、协议和 `SEEK_*` 覆盖。只使用 Rust 自有配置和记录，禁止探测、迁移或回退到旧目录、旧记录及旧命名空间。帮助、示例和诊断用 `arbitrate`。
- 保持[依赖图](../../../tests/dependency_graph.rs)。`core` 只补路径计算，`state` 保存归属记录，`tools` 持有 Manager、Git 适配和两工具，`agent` 装配会话，根 CLI 负责入口与宿主，`tui` 通过端口展示。优先使用现有依赖和标准库，禁止反向依赖及给 `state` 增加异步运行时。无新 crate、网络服务或数据库。
- Plan 2 消费同一 Manager 做前台隔离和子会话清理，Plan 3 负责后台与续作，Plan 4 负责无人值守编排。此处不开放 `agent`、`schedule_wakeup`、`/agents` 或 `/goal`，不接入上游未落地的 shell 路径映射。调度、Web 与阶段签收仍归各自计划。

## 2. 实施顺序与接口

按 T1 → T2 → T3 → T4 完成核心。T5 依赖 T2–T4，T6 依赖 T5，T7 可在 T4 后独立做，T8 依赖 T6，T9 汇总。每项先补对应失败用例，确认失败原因，再实现并跑对应测试，最后整理接口。下列文件均相对仓库根，新增文件按现有模块组织。§3 各行是实施时回填的验收索引。

### T1 项目路径、时钟与 Git 调用

- [x] 在 `crates/arbitrate-core/src/paths.rs` 补 `Paths::project_worktrees`，结果为既有 `project_dir(规范绝对项目路径)/worktrees`。复用会话的项目键、覆盖目录和规范化策略。Git 仓库顶层与项目路径可以不同，禁止按仓库顶层另算项目键。相对入口、同名项目、空格、非 ASCII 和两套 home 分别断言。构造、列举和只读路径计算不建目录。
- [x] 在 `crates/arbitrate-tools/src/lib.rs` 导出 `worktree`，在 `src/worktree/{mod,git}.rs`（相对该 crate）实现可共享的 `Manager`。构造时只解析路径和依赖，无 Git 探测。注入 UTC 时钟、ID 后缀源、Git runner 和取消信号。runner 以 cwd、分离的 OS 参数、可选 `stdin` 字节和受控环境执行，区分启动失败、退出码、stdout、stderr、超时及取消，并提供供 T4 使用的双向 `RefTransaction` 会话缝隙（`start` → `delete` + `prepare` → 等待 `prepare: ok` 并在持锁期允许调用方执行复核 → `commit`/`abort`，支持脚本替身在 `prepare` 后注入并发检出）。错误保留操作名和可读 Git 提示，输出截断或协议损坏不得解释成空列表或干净树。
- [x] 对照现有 `tools/git.rs` 与 checkpoint 的 Git 安全处理。支持 Git 自有的 linked worktree 元数据，验证 common dir 和登记关系。清除宿主继承的 `GIT_*` 环境变量（`env_clear` + 受控基础环境，Windows 按 `tools/git.rs` 保留 `SystemRoot`）并禁用系统/全局 Git 配置（`GIT_CONFIG_NOSYSTEM=1`、`GIT_CONFIG_GLOBAL=/dev/null`，Windows 为 `NUL`），关闭提示、hooks、外部 diff、fsmonitor 等外部执行路径，检查会执行外部过滤器的配置，有风险则在写前拒绝。仅允许 Manager 显式下发的单次 plumbing 参数：指向工作树外的临时 `GIT_INDEX_FILE`（所有退出路径 RAII 清理）、显式 `GIT_AUTHOR_*`/`GIT_COMMITTER_*` 身份（用于 T3 救援提交及禁用全局配置下的 reflog 兜底）与受控 `stdin`。只读命令禁可选锁。异步排空管道，常规命令取消时终止并回收子进程；活跃 `RefTransaction` 遇取消或超时须先写入 `abort\n` 并关闭 stdin、在有界宽限内等待 Git 自主释放 `.git/packed-refs.lock` 等锁文件，仅在无响应时才升级强制终止并附锁残留诊断，跨等待不持同步内存锁。用脚本化 runner 逐项断言 cwd、参数、环境、调用顺序、事务优雅中止及零调用路径，用隔离临时真仓验证 Git 语义。

### T2 创建、活动状态、磁盘发现和路径映射

- [x] 定义 `Worktree { id, path, branch, base }`、`create`、`status`、`list`、`list_from_disk` 和 `map_to_project`。路径保留原生类型，展示时单独处理。所有 Git 操作接收取消信号。ID 为 UTC `YYYYMMDD-HHMMSS-<6 位小写十六进制>`。同秒并发时独占领取，碰撞有限重试，禁止覆盖或接管既有路径、分支、锁和引用。
- [x] 空 base 取 `HEAD`。以 `rev-parse --verify --end-of-options <base>^{commit}` 解析单个提交，覆盖分支、标签和提交 ID。拒绝选项、控制字符、保留命名与无效分支。空 branch 取 `arbitrate/wt/<id>`，显式 branch 允许合法的非保留新分支。用 `git worktree add -b <branch> <绝对路径> <已解析 OID>` 创建，重名报错，不重置既有分支，不切换父进程 cwd。失败或取消仅清理可证明由本次产生且安全的资源，剩余路径给出诊断。
- [x] 用仅创建的 `update-ref` 将基线固定到 `refs/arbitrate/worktrees/<id>`。与上游相同，固定失败仍返回可用工作树并给诊断，绝不覆盖冲突引用。成功创建才加入进程内活动表。`list` 只读活动快照。活动期间持有跨进程独占租约，退出、keep 或 Manager 最后一个持有者释放时解除，崩溃由 OS 解锁，不自动删除工作树。
- [x] 在 `crates/arbitrate-state/src/worktree.rs` 定义归属记录及同步读写并经 `lib.rs` 导出（配套 `crates/arbitrate-state/tests/worktree.rs`）。按 Schema §1 权限约束，在项目工作树根的独立管理子目录按 ID 保存锁及最小归属记录，工作树内无管理文件。记录用 Rust `schema_version = 1`，含项目与仓库身份、ID、原分支及是否自动、创建 OID、固定结果和收尾状态，按既有原子写规则发布为 `<id>.json`。用稳定 `<id>.lock` 和 `File::try_lock` 跨进程互斥，同实例按 ID 串行化；遵循 D08 规则**永不删除 `<id>.lock`**（避免 Windows `STATUS_DELETE_PENDING` 与 Unix inode 双持有），且 `Drop` 中显式 `unlock()`。先取得租约再发布对象，记录失败保留现场并说明恢复路径。异步调用方将可能阻塞的文件操作移出事件循环。重启后损坏、未知版本、冲突或缺证时允许列出真实登记，拒绝破坏性操作。T9 回写记录格式和回收生命周期。
- [x] `list_from_disk` 一次读 `git worktree list --porcelain -z`，按记录解析路径、HEAD、branch、detached、locked、prunable，保留含空白的路径，覆盖末尾无空记录与换行边界。仅展示自有根直属、ID 合法且由该仓库登记的工作树，排除主树、外部树、同名前缀和管理目录。对 `worktrees_root` 及比较路径执行不建目录的“最长已存在祖先规范化”（叠加 Windows `\\?\` 剥离、盘符大小写与 `/` `\` 统一），确保符号链接 `$SEEK_HOME`（如 macOS `/var` → `/private/var`）与真实 Git `realpath` 输出在 `create`、`list_from_disk`、`cleanup` 和 `map_to_project` 中口径一致。去掉 `refs/heads/`，游离分支为空，列表 base 为当前 HEAD，创建结果 base 为固定基线。空结果返回空集合，Git 失败上抛。
- [x] `map_to_project` 仅对活动表按路径组件最长匹配，把树根和子路径映射回项目，空值、外部或相似前缀保持原样。测试创建后、keep 后、并发读和重启差异。映射结果不能充当删除凭据。

### T3 退出与救援

- [x] `cleanup(path, if_dirty)` 只接受绝对路径，缺省、空或 `keep` 表示保留脏树，只有 `discard` 表示显式丢弃，其余在变更前报错。校验直属路径、真实路径、common dir、Git 登记、归属记录或本次创建凭据、分支和租约。调用方 `Manager` 对自身活动树执行清理时复用/移交已持有的活动租约句柄，不重开同 ID `<id>.lock` 以免同进程自锁；非活动树按 `try_lock` 抢占。拒绝根、外部、路径穿越、符号链接或 junction 替换、其他进程活动树、锁定树及无法确认的状态。复核时发现变化即停止。
- [x] `status` 以 `status --porcelain=v1 -z --untracked-files=normal` 计逻辑记录，重命名的第二路径不另计。分别验证已暂存、未暂存、删除和仅未跟踪。按上游 Git 默认语义，ignored 文件不计 dirty，不属于未跟踪救援承诺，普通移树可能一并移除。工具说明明确该边界，用仅含 ignored 构建产物的树验证 cleaned 和 GC。干净树即使请求 discard 也按 cleaned 处理。脏树 keep 返回路径、分支和数量，保留目录、分支、固定引用和归属记录。三种成功均从活动表注销，普通失败保留可重试状态。
- [x] 丢弃前构造可恢复的 Git stash 结构。以原 HEAD 为第一父、索引快照提交为第二父、存在未跟踪文件时以独立树提交为第三父，工作树提交保存跟踪文件的实际内容。用隔离临时索引和 Git plumbing，指定本次提交身份，避免依赖用户全局配置。原索引、原文件及用户 `refs/stash` 在救援验证前不动。仅未跟踪也必须生成有效对象。嵌套仓库、子模块、冲突索引或过滤转换等导致无法完整保护应救援内容的情况一律拒绝可能删文件的操作，包括普通移除和 GC。
- [x] 以 UTC `YYYYMMDD-HHMMSS-<16 位小写十六进制后缀>` 创建 `refs/arbitrate/discarded/<ts>-<unique>`，原子仅创建，同秒冲突重试。救援锁采用位于 Arbitrate 状态根下、按 `sha256(规范化 git common dir)` 命名的常驻锁文件（遵循 D08 永不删除且 `Drop` 显式 `unlock()`，避免污染用户 `.git/` 及 `core.sharedRepository` 权限冲突），实施非对称读写互斥：T3 丢弃在发布前取得**共享锁**（允许同秒并发丢弃；若遇 T4 短暂持有独占锁则在取消信号约束下有界重试）并持有至移树完成或安全退出；T4 `prune_discarded` 仅在发现到期候选引用后尝试**非阻塞独占锁**，锁忙跳过，得锁后重验再删。测试暂停在回读后并从另一进程运行 `gc --older-than 0`，确认引用仍在，结束后再验证可回收。校验非空 OID、引用回读及树内容覆盖，再核对 HEAD、索引、文件内容和归属。任一步失败不得 reset、clean 或 remove。验证成功才允许在该树重置并清除已救援的未跟踪项，随后普通 `worktree remove`，禁止强制移除或仓库级清扫。清理中途失败必须给出救援引用和剩余路径。用新检出和 `git stash apply --index <ref>` 实际还原并比较字节与暂存状态，覆盖混合修改、二进制、删除、仅未跟踪、同秒并发及既有用户 stash。
- [x] cleaned/discarded 均记录显式退出意图后先移树、再按预期 OID 尽力删除本次固定引用，保留分支。未固定时不删同名引用。固定引用删除失败时按显式退出语义重试，后续 GC 不得改为删除分支。部分失败保留诊断和可追溯记录，确认收尾成功后删除 `<id>.json` 归属记录（保留可复用的 `<id>.lock`）。对取消、Git 拒绝、重试、引用被换和崩溃后重开分别断言磁盘状态。

### T4 两类回收

- [x] `prune_discarded` 和 `prune_orphans` 分别枚举各自 Rust 前缀，严格解析完整名称和 UTC 日期，按固定时钟验证早于、等于、晚于截止点。`prune_discarded` 仅在存在到期候选时尝试 T3 仓库级救援锁的非阻塞独占锁，锁忙跳过；只删除仍为预期 OID 的直接引用，跳过畸形及晚于对应截止点的记录，禁止跟随符号引用。默认救援保留 48h，`older-than=0` 清理所有已到当前时间的合法救援，负值按有符号时间差计算。孤儿默认 168h，`orphan-after<=0` 完全跳过。均不执行 `git gc`。
- [x] 孤儿回收先按 ID 时间过滤，跳过活动和租约冲突者，重查归属、工作树登记及锁。遇 T3 显式退出意图，只有路径确实不存在、有效登记已消失且固定引用匹配记录时才重试删除该直接引用并删除 `<id>.json`（按 D08 保留 `<id>.lock`）。此路径始终保留分支，不要求分支已合并，不重新移树。树仍在或证据不全则跳过并提示。验收覆盖带未合并提交的干净树显式退出后删引用失败，重启到期回收仅完成引用收尾。
- [x] 对真正的孤儿核对创建基线、实际工作树 HEAD 和拟删除自动分支尖端均可从调用项目 HEAD 到达，分别检查 `merge-base --is-ancestor` 非祖先与 Git 错误。分支已切换、未合并、脏、锁定、文件不全或不确定时跳过并诊断，禁止以创建基线代替最新提交。
- [x] 普通移树成功后再处理原自动分支和固定引用。当工作树目录已外部消失（`NotFound`，非权限错误），仅在确认 porcelain 与管理目录均未锁定、无其他项目或工作树占用、归属与可达性仍可证明、且 `<git-common-dir>/worktrees/<admin_name>/gitdir` 精确指向该受管 `<wt_path>/.git` 时，仅删除该单个 `<admin_name>` 陈旧元数据目录（禁止仓库级 `git worktree prune`），再进入分支删除。权限错误、Git 拒绝且目录仍在均保留。只对孤儿自动分支通过 T1 `RefTransaction`（`git update-ref --no-deref --stdin`）发起带预期尖端 OID 的引用事务，在 `prepare: ok` 后、`commit` 前复核全部工作树的检出占用。若出现新的检出、分支改动、取消或无法确认，立即发送 `abort`（遵守 T1 优雅中止）并保留重试入口。覆盖外部 Git 在初查后以同一 OID 检出该分支，不能仅凭 OID 一致删除。项目锁只协调本产品进程，不承诺与任意外部 Git 操作全局互斥。自定义分支始终保留。自动分支删除失败时保留固定引用和 `<id>.json`，避免下次枚举遗漏。确认分支已不存在、已按条件删除或应保留后，才按预期值删除固定引用并删除 `<id>.json`（保留 `<id>.lock`）。逐项失败给诊断并继续，按成功删除的固定引用计数，枚举失败和取消向上返回。测试并发创建/退出与两进程 GC 互斥、移动尖端或锁冲突导致分支删除失败后下次安全重试、单条目陈旧元数据清理（不伤外部工作树）和两套项目路径共用同一 Git 仓库。

### T5 两个内置工具、权限和保留名

- [x] 在 `crates/arbitrate-tools/src/tools/` 增加两工具并由现有模块导出（在 `crates/arbitrate-tools/tests/worktree.rs` 覆盖核心与工具集成测试）。构造器持非空共享 Manager。schema 固定字节，严格解码对象，拒绝未知键及错误类型。enter 可选字符串 `branch`、`base`。exit 必填非空字符串 `path`，可选 `if_dirty` 枚举 keep/discard。字段错误走现有 ToolError，显式空策略交 Manager 取 keep，非法策略返回 `cleanup_error`。两工具始终按非只读串行调度。
- [x] 对照 `permission.rs` 与注册表最终参数检查，显式覆写两者的 `Tool::plan_analyze_check`。流式和非流式在最终参数下均拒绝 PlanAnalyze，直接调用也要防绕过，Yolo 不例外。`exit_worktree::execute` 固定判定序：① 先检查 `Workflow::PlanAnalyze`（含 Yolo 一律拒绝，零 Git/写盘），② 严格解码并校验 `path`（字段错走 `ToolError`）与 `if_dirty`（非法策略直接返回/委托 `cleanup_error`，零 Git/写盘、不弹窗、不记会话授权），③ 仅对合法 `""`/`"keep"` 或 `"discard"` 走对应 `Kind` 的 `Policy::authorize_effect`，④ 执行 `Manager::cleanup` 并在写前重验代际与 `EffectPermit`。拒绝时以工具结果返回，零进程、零目录。不得借用只读 `Kind::Git` 放行。按总纲约束 6 和 Schema §9.1，Rust 对上游直接调用 Manager 的变更增加权限校验。
- [x] 在 `arbitrate-tools::permission` 为创建、普通退出（空值或 keep）、显式 discard 定义三个互不共享会话授权的 `Kind`，接入 `Policy::authorize_effect`、审批摘要、拒绝提示和穷尽匹配。摘要写明分支与 base 或目标路径与 keep/discard，显式丢弃须可辨认。普通与 PlanExecute 下 Deny 拒绝，Ask 按已有审批授权规则处理，无授权或回调失败则拒绝，Yolo 允许。PlanExecute 的 bash/write/edit 预批准不外推，创建授权不授予退出权限。验证 TUI 用 A 对 keep 授予会话权限后，下次 discard 仍需独立审批，拒绝后树与引用不变。保留受管路径限制，不触发父工作区检查点。测试 Deny、Ask 同意及拒绝、Yolo、计划预批准与审批后策略变化，未经授权不启动 Git、不写盘。
- [x] 按以下 wire 文本逐字节断言。Manager 操作错误由工具正常返回失败文本，保留 Git 诊断。取消按既有调度语义传播。Rust 枚举穷尽匹配，消除未知成功状态。救援提示在右括号后。

```text
[worktree: created path=<path> branch=<branch> base=<oid>]
[worktree: failed reason=create_error] <hint>
[worktree: cleaned]
[worktree: kept path=<path> branch=<branch> changes=<n>]
[worktree: discarded changes=<n>] rescue stash at <ref>
[worktree: failed reason=cleanup_error] <hint>
```

- [x] `tools/session.rs` 的 `BuiltinDependencies` 增加可选 Manager，同步所有构造点和测试替身。只在存在时成对内建，先检查预注入四保留名，再注册，之后进行 MCP 发现、白名单、冻结。将“预注入禁止”与“实际注册的内置名可选”拆开，装配内部传递可信集合，通用 `apply_tools_whitelist` 不因同名注册而放行。`mcptool/bridge.rs` 继续对四名强制加服务前缀。完整静态配置从 24 到 26，MCP 另计。工具缺失、另两名与冒充名仍按未知处理，CLI 退出 2。

### T6 会话与自动清理

- [x] 在 `crates/arbitrate-agent/src/session.rs` 的 SessionBuilder 构造一次 Manager，注入 T5 并由 SessionRuntime 共享，切换 active ID 不丢失活动表。非 Git、无 Git 可执行文件均保留工具 schema，实际调用返回有提示的失败。路径构造失败才降级缺少 Manager 并给诊断。普通项目、非 Git、不同时间和重启对比两工具 schema 字节。
- [x] 在 `src/cli/headless.rs` 的 `start_detailed` 成功后、进入 TUI 或首轮请求前运行有界的自动 GC，每次根会话启动仅一次。两步共享默认 5s 总时限（可注入测试覆盖）：先 48h 救援再 168h 孤儿，第一步普通 Git 失败仍继续第二步，总时限耗尽则停止第二步；若期间收到会话取消，立即中止 GC 并调用 `runtime.shutdown().await` 释放会话锁、MCP 与 LSP 后返回，不进入 TUI 或首轮请求。当项目不在 Git 仓库内或缺少 Git 可执行文件时，启动自动 GC 静默跳过且不写 stderr（保持 `-json` 等无界面模式 stderr 洁净，避免回归 `tests/cli_json_ndjson.rs`；显式 `arbitrate worktree list|gc`、`enter_worktree`/`exit_worktree` 与 `/worktrees` 照常报 Git 错）。真仓内的 GC 诊断仅写 stderr（`worktree: prune discarded:`、`worktree: prune orphans:` 和逐项提示），不写模型上下文或 JSON/NDJSON。预分发、列表等短命令、失败装配、子会话和刷新不触发。
- [x] 按 D10 和 Schema §9.1，`--no-save` 禁止启动两项 GC，保留工具注册与只读列表。显式执行的受管工具副作用独立于自动持久化，仍须满足 T5 权限，执行后不得开启会话、记忆或检查点持久化。分开验证未调用时三目录初始不存在和已有数据两组快照，及显式创建、保留、退出的精确变更集合。已有数据放过期引用、脏树、旧目录和旧分支诱饵，另验有盘正例确实回收。禁止用跳过整个会话的用例替代。
- [x] 更新 `crates/arbitrate-{tools,agent}/tests/` 中 session、dynamic_slots、registry_tools、registry_mcp、support/tools 等受影响装配与 `tests/cli_tools_whitelist.rs`、`tests/cli_session_nosave.rs`、`tests/cli_json_ndjson.rs`、`tests/mcp_client_stdio.rs`。原依赖四名全拒绝的回归改用仍未开放的名称，增加受支持部分、非 Git 静默跳过与缺 Manager 的对照。

### T7 预分发 CLI

- [x] 在 `src/cli/mod.rs` 把 worktree 从占位移至真实预分发，更新 `src/cli/help.rs` 去掉顶层帮助中 `worktree` 的 `(planned)` 标注，新增 `src/cli/subcommands/worktree.rs`，经同级 `mod.rs` 分发。按 [CLI fixture](../../../tests/fixtures/cli-subcommands.json) 的 worktree 组和两个叶子覆盖前置顺序、TTY 与非 TTY、无凭据和无 Git 的帮助。保留原 fixture。无参数、help、-h、--help 为组帮助 stdout/0，未知动词 stderr/1 并提示 `arbitrate worktree help`。叶子 -h/--help 输出对应 usage 和 `arbitrate: flag: help requested` 到 stderr/1。未知 flag、缺值或错误值打印错误与 usage，运行错误带分组前缀，均 stderr/1。
- [x] 复用 `src/cli/args.rs` 的叶子解析，单/双横线、等号或独立值、遇首个位置参数或 `--` 截止，剩余位置忽略。每个重复值即时校验，全部合法取最后值。gc 支持 `--older-than`、`--orphan-after`，共享精确有符号纳秒解析，保留原有其他命令秒级取整。验证 0、负数、组合、亚秒、溢出、`168h` 成功及 `7d` 失败。
- [x] `list|ls` 总时限 10s，按 ID 降序，表头 WT-ID、BRANCH、PATH，格式 `%-22s  %-30s  %s`，不截断。空表 stdout 为 `no arbitrate-managed worktrees in this project`。两种成功均退出 0。非 Git 和超时按 `arbitrate: worktree list: ...` 失败。
- [x] `gc` 两步共用 30s。第一步失败直接退出 1。成功依数量打印 `no discarded refs to prune`、`pruned 1 discarded ref` 或 `pruned N discarded refs`。启用孤儿回收时再打印 `no orphan worktrees to collect`、`collected 1 orphan worktree` 或 `collected N orphan worktrees`。逐项诊断 stderr，第二步整体失败保留第一步 stdout，错误含 `worktree gc: orphan pass:` 并退出 1。成功退出 0。
- [x] 新增 `tests/cli_worktree.rs`，调整 `tests/cli_scaffold.rs` 对占位动词的断言并验证顶层 `arbitrate --help` 不再将 `worktree` 标为 `(planned)`，复核 `cli_contract`、`cli_pathprompt` 及 buffered 分派。验证不误入交互向导、PATH 提示、会话和 TUI，不以更新 fixture 掩盖流或退出码差异。

### T8 异步 TUI 面板

- [x] `crates/arbitrate-tui/src/ports.rs` 的 `M4Slots.worktrees` 改为支持可取消异步列举的 WorktreePanelProvider，返回面板所需行或错误。同步快照方法仅用内存。由 `src/cli/tui_host.rs` 在移交 runtime 前取得共享 Manager，装配适配器。TUI 不引入新的 tools 依赖。
- [x] 在 `commands.rs`、`interaction.rs` 替换该命令占位，经 `CommandRequest::Worktrees` 和 `run.rs` 的 `Effect::Command` 分派，补齐宿主与测试的穷尽匹配。忽略尾参，流式中允许。5s 总时限，单次磁盘列表，无逐树 status，不阻塞帧循环，退出取消和旧请求迟到不得污染新视图。经 `CommandDone` 进入滚动区，禁止向终端直写。
- [x] 无 Manager 显示 muted unavailable，Git 错误显示 `/worktrees: <error>`，空表提示 `agent` 隔离或 `enter_worktree`。非空按 ID 降序，表头同 CLI，ID/分支按上游 22/30 截断、列间一个空格，路径完整。末尾提示 `git -C <path> status` 和 `arbitrate worktree gc`。在 TUI `tests/{contracts,commands}.rs` 和根 `tests/cli_tui.rs` 脚本覆盖四态、流式、取消与超时，保留其他 M4 槽位占位测试。

## 3. 行为覆盖记录

上游省略 `internal/` 前缀的包均相对该目录。实施时在本表最后一列填入实际 Rust 测试名及结果，偏差写明依据。跨包调用另对照 `docs/prd/archive/feature-subagent.md` §3.8 和 `cmd/seek/main.go` 的 905–908、1406–1435、1524–1527、2506 附近。

| 上游源码或同包测试锚点 | 任务与 Rust 验收场景 | 实施证据 |
| --- | --- | --- |
| `worktree/git.go`、`worktree.go`、`TestNewManager_NilSafe`、`TestCreate_*` | T1–2，非空依赖、惰性构造、正常与自定义分支/base、解析失败、并发、固定失败 | 通过。`paths::worktree_roots_are_project_scoped_and_lazy`、`worktree_prepare_cancellation_leaves_ref_and_releases_lock`、`worktree_unpinned_creation_is_usable_and_cleanable`、`concurrent_rescues_leave_stash_and_parent_index_untouched` |
| `TestListFromDisk_*`、`TestMapToProject_*` | T2，过滤、空集合、branch/base、Windows、Git 失败、重启、内外映射 | 通过。`create_map_status_keep_restart_and_clean`、`aliased_home_uses_real_paths_but_rejects_replaced_leaf`、`worktree_list_reopens_managed_trees_in_descending_order`。Windows 原生验证留待 CI |
| `TestStatus_*`、`TestCleanup_*`、`stashForDiscard` | T3，干净、保留、丢弃、非法策略、救援失败。按 M4 §3.2 加固未跟踪恢复、救援与 GC 互斥、归属与不可证明时拒删 | 通过。`discard_restores_staged_working_and_untracked_bytes`、`worktree_failed_rescue_publication_leaves_worktree_intact`、`worktree_gc_cannot_delete_a_prepared_rescue`、`worktree_discard_retains_files_that_arrive_after_rescue` |
| `TestPruneDiscarded_*`、`TestPruneOrphans_*` | T4，年龄、畸形、活动、未合并、拒删、目录已失、自动分支。按 M4 §3.2 加固实际尖端、原子条件删除、外部检出保护、显式退出与孤儿失败分流重试 | 通过。`gc_protects_leased_dirty_and_unmerged_tips`、`other_process_cannot_collect_a_live_lease`、`gc_only_removes_owned_stale_metadata_and_preserves_custom_branches`、`worktree_orphan_collection_rechecks_same_oid_checkout_after_prepare`、`worktree_explicit_exit_retries_pin_without_deleting_unmerged_branch` |
| `tools/{enterworktree,exitworktree}` 的 `TestTool_*`、`TestNew_*`、`TestExecute_*`、`TestFormatResult*` | T5，参数透传、schema、错误分流和前缀。按总纲约束 6 与 D11 覆盖两轴、keep/discard 授权隔离、审批代际和拒绝零副作用 | 通过。`worktree_tools` 四项含 `worktree_exit_requires_separate_discard_approval_and_checks_strategy_first`，另有 `worktree_names_require_trusted_registration_before_whitelisting` 和 `registry_mcp` |
| `cmd/seek/main.go` 的 Manager、注册与 TUI 装配 | T5–6，真实内置名、MCP、白名单、非 Git、启动 GC。按 D10 跳过无盘自动 GC；非 Git/无 Git 启动 GC 静默跳过以保住 `-json` 无 stderr 契约（对照 `tests/cli_json_ndjson.rs`），显式工具/CLI/TUI 仍报 Git 错 | 通过。`worktree_tools_can_be_selected_in_a_non_git_project_without_saving`、`worktree_startup_gc_skips_no_save_and_runs_for_a_saved_session`、`worktree_startup_gc_deadline_cancels_git_and_continues_to_inference`、`no_save_worktree_creation_and_cleanup_only_write_the_managed_worktree_state`、`saved_startup_is_quiet_with_git_missing_from_path` |
| `worktreecli/worktreecli.go`、`TestRun_*`、`TestGC_BadDurationArg` | T7，帮助层级、解析、超时、输出流、排序、计数和退出码 | 通过。`cli_worktree` 七项含 `worktree_help_precedes_runtime_setup`、`worktree_gc_rejects_invalid_repeats_before_opening_the_repository` 和 `worktree_gc_keeps_the_discard_count_when_the_orphan_pass_fails` |
| `tui/commands.go`、`TestCmdWorktrees_*` | T8，缺席、空、表格与宿主错误，按 M3 异步命令模型验证取消与迟到 | 通过。`worktrees_renders_provider_states_in_scrollback`、`worktrees_timeout_cancels_provider_before_reporting`、`worktrees_discards_a_replaced_panel_result` 和 `worktrees_reports_git_error_in_scrollback` |

## 4. T9 验证与交付

- [x] 仅在获准实施后运行定向测试。使用临时仓库和隔离的 home、会话目录、Git 配置及本地身份。覆盖 Git 缺失、非 Git、无提交、跨平台路径、父仓库内容/索引/分支不变、旧数据与旧引用诱饵字节不变。固定时钟与替身覆盖竞态和失败，真实 Git 覆盖重启、恢复及跨进程互斥。
- [x] 执行下列门禁。检查依赖图、锁文件与新增的构建和运行路径，按 [CI](../../../.github/workflows/ci.yml) 核对 Linux musl 静态链接与冒烟、依赖审计和各平台专项门禁。记录本地平台，交叉检查与原生结果分列。

```sh
cargo test -p arbitrate-core --locked --test paths -- -q
cargo test -p arbitrate-state --locked --test worktree -- -q
cargo test -p arbitrate-tools --locked --test worktree --test permission --test dynamic_slots --test registry_tools --test registry_mcp --test plan_mode_tools -- -q
cargo test -p arbitrate-agent --locked --test session_runtime -- -q
cargo test -p arbitrate-tui --locked --test contracts --test commands --test runtime -- -q
cargo test --locked --test cli_worktree --test cli_scaffold --test cli_contract --test cli_pathprompt --test cli_subcommands_buffered --test cli_tools_whitelist --test cli_session_nosave --test cli_json_ndjson --test cli_tui --test mcp_client_stdio -- -q
cargo test --locked --test dependency_graph -- -q
cargo test --locked --all-features --test dependency_graph -- -q
cargo fmt --check --all
cargo clippy --workspace --locked -- -D warnings
cargo test --workspace --locked -- -q
```

- [ ] 实施 PR 同步回写 D11 的工作树授权、D15 的已开放两名和防冒充约束、[M3 §3.3](../../plans/m3-tui.md#33-核心跨层-trait-与模块接口) 面板接口、Schema 的归属记录与无盘边界，补全 §3 证据。按[代码评审流程](../../workflows/code-review.md)复核。实现 SHA 的 Linux、macOS、Windows 原生 CI 全部通过后更新迁移表对应行及批次归档，链接本计划与覆盖表。PR 检查通过后按仓库集成规则合并。计划评审阶段不执行以上步骤。

## Review Status

- **状态**：已通过（已冻结）
- **计划基线**：正文第 1–120 行（含末行 LF，排除本节及前置空行），SHA-256 为 `be3c0efee180689a4faa91d698fecacc975df2ad2703ed01d4ec7acd6e9e43f6`。实施勾选与 §3 实施证据回填不改变评审范围。
- **本次阶段**：增量评审（继承既有 2 轮完整评审基线，对 T1–T9 全维度交叉复核）
- **常规预算**：完整评审 2/3，首次增量评审 2/2
- **后续阶段及本次实际轮次**：首次增量评审 2 轮（第 1 轮三路并行静态核查并修正 1 项 P0 + 9 项 P1；第 2 轮独立复核修正 1 项 P1 并验证通过）
- **评审基线**：Rust `main @ c87638b`，§1 所列总纲与阶段契约，M4 正文 SHA-256 `e014652bdc0bd46303090207a8749082c2674b47fd6901be3d2903e423162af3`，本地 Seek `cb27b90d2979f5f840526100b28ade586d034df9` 的 §3 所列设计、源码与同包测试。
- **功能覆盖**：§3 八组锚点对应 T1–T8，T9 负责验证和归档；非 Git/无 Git 启动 GC 静默跳过已记录于 §3 第 6 行。其余 M4 能力按 §1 移交。
- **完整评审覆盖及复核**：已完成（既有完整评审 2 轮 + 本次首次增量评审 2 轮独立复核均已通过；仅静态核对，实际测试证据待实施）。
- **已解决 P0/P1**
  - `M4-1-P1-01`（T2–T4）按总纲约束 4、5 与 `TestStatus_*`、`TestCleanup_*` 明确 state 归属记录、ignored 边界及救援发布到移树期间的并发保护，已补全恢复和并行 GC 验收。
  - `M4-1-P1-02`（T3–T4）按 `PruneOrphans` 和 M4 §3.2 分开显式退出与孤儿重试，核对实际尖端、检出占用与条件删除，失败保留重试入口。已核对未合并分支、并行检出和失败再试场景。
  - `M4-1-P1-03`（T5–T6）按总纲约束 6、D10/D11、`permission.rs` 与 `modal.rs` 补齐两轴、分类授权和无盘显式操作。已核对 keep 授权不能放行 discard、拒绝无副作用及审批后策略变化。
  - `M4-1-P0-01`（T1、T4）按 `git-update-ref(1)` 为 `GitRunner` 补齐受控 `stdin` 与双向 `RefTransaction` 会话缝隙（支持 `prepare: ok` 后复核及替身注入并发检出），并要求活跃事务遇取消/超时先优雅 `abort\n` + 关 stdin 等待 Git 释放 `.git/packed-refs.lock` 后才升级强杀，已复核通过。
  - `M4-1-P1-04`（T1、T3）按 `tools/git.rs` 与 `git-update-ref(1)` 解除 T1 环境禁令与 T3 plumbing 冲突：清除宿主 `GIT_*`、允许 Manager 受控临时 `GIT_INDEX_FILE`（RAII 清理）及 `GIT_AUTHOR_*`/`GIT_COMMITTER_*` 身份兜底，已复核通过。
  - `M4-1-P1-05`（§1、T2–T4）按 D08 与 `session/store.rs` 明确 `<id>.json` 收尾删除而 `<id>.lock` 永不删除且 `Drop` 显式 `unlock()`，避免 Windows `STATUS_DELETE_PENDING` 与 Unix 双持有，并规定 `cleanup` 复用本 `Manager` 活动租约句柄防止同进程自锁，已复核通过。
  - `M4-1-P1-06`（T3–T4）按 `rust-toolchain.toml`（1.90.0）与 `m2-state-schema.md` 将仓库级救援锁置于 Arbitrate 状态根（按 `sha256(规范化 git common dir)` 命名、按 D08 永不删除），采用非对称读写锁（T3 共享锁支持同秒并发丢弃、T4 仅发现到期候选后尝试非阻塞独占锁），避免污染用户 `.git/` 与 `core.sharedRepository` 冲突，已复核通过。
  - `M4-1-P1-07`（T2）按 `paths.rs` 补齐不建目录的“最长已存在祖先规范化”（覆盖 macOS `/var` → `/private/var` 符号链接 `$SEEK_HOME` 与 Windows `\\?\`/盘符/分隔符），统一 `create`/`list_from_disk`/`cleanup`/`map_to_project` 路径口径，已复核通过。
  - `M4-1-P1-08`（T4）按 `git-worktree(1)` 与 `TestPruneOrphans_DirGoneStillCollects` 明确目录已失（`NotFound`）且未锁定时仅核验 `<git-common-dir>/worktrees/<admin_name>/gitdir` 后删除该单个陈旧元数据目录，禁止仓库级 `git worktree prune`，已复核通过。
  - `M4-1-P1-09`（T5）按 `permission.rs`、`registry.rs` 与 `exitworktree.go` 固定 `exit_worktree::execute` 判定序（`Workflow::PlanAnalyze` → 严格解码 `path` 与非法 `if_dirty` 返回 `cleanup_error` 零弹窗/零授权 → 仅合法策略走对应 `Kind` `authorize_effect` → 写前重验 `EffectPermit`），已复核通过。
  - `M4-1-P1-10`（T6、§3）按 `headless.rs`、`session.rs:1350` 与 `tests/cli_json_ndjson.rs:173` 明确启动自动 GC 默认共享 5s 超时与取消先调 `runtime.shutdown().await` 释放会话资源，并规定非 Git/无 Git 启动 GC 静默跳过以保住 `-json` 洁净 stderr（显式 CLI/工具/TUI 仍报 Git 错），已复核通过。
  - `M4-1-P1-11`（T7）按 `src/cli/help.rs:31` 补齐移除顶层帮助中 `worktree` 的 `(planned)` 标注并在 `tests/cli_scaffold.rs` 验收，已复核通过。
  - `M4-1-P1-12`（T2、T5、T6、T9）将 §4 定向 `cargo test` 从零匹配子串过滤改为精确 `--test <target>`（含 `paths`、`worktree`、`session_runtime`、`contracts`/`commands`/`runtime`、`cli_scaffold`/`cli_contract`/`cli_pathprompt`/`cli_subcommands_buffered`/`cli_json_ndjson`/`mcp_client_stdio` 等），消除零匹配假绿与漏跑，已复核通过。
  - `M4-1-P1-13`（T1）按 `tools/git.rs:761-781` 将“空 `GIT_CONFIG_GLOBAL`”修正为 `GIT_CONFIG_GLOBAL=/dev/null`（Windows 为 `NUL`），并明确 Windows 受控基础环境保留 `SystemRoot`，已核对原代码验证通过。
- **未解决 P0/P1**：无
- **延后 P2**：无新增。M4 阶段记录的 Plan 2 迁移表落点由对应计划处理。
- **最终开工结论**：具备开工条件，实施需另行授权。
