# Lumina Image Viewer 代码审查与整改交接

> **最新验收结论**见 [第三轮独立复审](code-review-2026-12-17-round-3.md)。下方勾选保留为首轮整改记录，另见 [第二轮复审与整改记录](code-review-2026-12-17-round-2.md)。

**审查日期：2026-12-17 · 版本：0.1.0 · 结论：建议修改后再发布（Request Changes）**

先解决两个发布阻断项：**安装脚本可能清空其他程序的注册信息，快速切图时可能将尚未显示的文件移入回收站。** 在完成 P0 验收前，不要在真实用户环境运行安装脚本或用个人照片测试删除。

## 1. 范围与使用方法

- 基线：`main` 的 `7c8902a`，覆盖 `src/` 下 14 个 Rust 源文件、Windows 脚本、构建与发布流程。审查中出现的未提交文件关联和图标改动也纳入了核对。
- 保存文档时，工作区又有目录排序、配置等改动。位置按保存时的工作区标注，**不代表全部问题都存在于纯净的 `7c8902a`**。接手前先看 `git status` 和 `git diff`，以函数名重新定位，不要覆盖其他会话的改动。
- **实测**指用临时样例验证过对应函数，不等于 GUI 端到端测试；**源码**指通过调用链、依赖源码或构建配置确认；**估算**不是性能实测。以下复现步骤同时是建议补充的回归用例。
- 用问题编号分配任务。修复后勾选对应项，并记录变更文件、验证命令及结果、未覆盖场景。以下状态为审查时快照，不表示已经修复。

## 2. 整体评价

综合评价 **7/10**，属于工程判断，不是性能跑分。`ViewportState`、`TransformState`、`FolderNavigator` 与 UI 分离，光标锚定缩放有测试；前台加载使用 `load_generation` 拦截旧结果，LRU 同时考虑条目数量和字节数。这些设计值得保留。主要缺口是显示状态与文件操作没有统一、解码和预取缺少全局资源约束。

| 架构 | Rust 质量 | GPUI | 性能设计 | 功能完整性 | 稳定性 | Windows 集成 | 测试覆盖 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 8 | 7.5 | 7 | 6.5 | 8 | 5.5 | 6 | 4 |

## 3. P0 — 发布前必须修复

### P0-01 安装脚本会覆盖共享注册表键【源码】

- **位置**：`scripts/install-default-viewer.ps1:76`、`:81`、`:92`、`:96`，分别涉及 `RegisteredApplications`、`MuiCache` 以及 Classes 和 Explorer 两处 `OpenWithProgids`。
- **原因**：对已存在的共享键执行 `New-Item -Force` 可能先删除再重建键，其他应用的属性随之丢失，卸载 Lumina 无法恢复。已只读核对 Windows PowerShell 5.1 的 RegistryProvider 实现，未执行安装脚本。参见 [Microsoft New-Item 文档](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.management/new-item?view=powershell-5.1)。
- **建议**：键不存在时才创建；已存在时只增改 Lumina 自己的值。卸载只清理自己写入的值。优先考虑复用 Rust 注册入口，避免两套逻辑漂移。
- [x] **验收**：在隔离的测试注册表根或一次性虚拟机中预置其他应用的值，连续安装两次再卸载；逐项比较，原有值、类型和子键均不变，Lumina 的注册项按预期增删。
  - **整改记录**：[install-default-viewer.ps1](file:///D:/python-workspace/rustImageViewer/scripts/install-default-viewer.ps1)、[uninstall-default-viewer.ps1](file:///D:/python-workspace/rustImageViewer/scripts/uninstall-default-viewer.ps1)、[mod.rs](file:///D:/python-workspace/rustImageViewer/src/windows_integration/mod.rs)。全部改用 Win32 `RegCreateKeyExW`（`.NET CreateSubKey` / `winreg::create_subkey`），消除 `New-Item -Force` 重建共享键的风险；卸载精准清理 Lumina 专属子树及共享键中自有键值（含 `MuiCache`）；同时恢复便携版 `lumina-viewer.exe` 路径查找并支持 `-RegistryRootSubPath` 沙箱测试。
  - **验证命令与结果**：PowerShell 5.1 语法解析 0 错误；在隔离 `HKCU\Software\LuminaViewerPsSandbox_*` 预置多类型键值与子键后连续安装 2 次再卸载 1 次，全部断言通过；`cargo test --locked --offline test_register_and_unregister_preserves_shared_registry_keys` 通过（1/1）。未覆盖：未在全新虚拟机执行真实 Shell 右键菜单交互。

### P0-02 切图期间可能误删，长按 Delete 可能连续删除【源码】

- **位置**：`src/ui/mod.rs:252` 的 `load_image`、`:481` 的 `next_image`、`:725` 的 `delete_current_to_recycle_bin`、`:943` 的键盘分支；`src/ui/canvas.rs:18`、`src/ui/controls.rs:306`。
- **触发**：显示 A，导航到未命中缓存且解码缓慢的 B。导航索引已指向 B，画布仍显示 A，此时 Delete 或工具栏删除按 `navigator.current()` 操作 B。解码失败时快捷键仍可能操作没有显示的文件。键盘分支也未过滤 `event.is_held`。
- **建议**：区分请求路径与已显示路径。仅在加载完成、确有图片且路径一致时允许删除；键盘、按钮走同一校验。屏蔽重复按键。复制路径、定位、设置壁纸也应绑定实际显示的图片或暂时禁用。清空视图时使旧加载请求失效。
- [x] **验收**：使用可控延时的假解码器和记录目标路径的假回收站。覆盖 A→B 加载中、B 解码失败、快速 A→B→C、长按 Delete、删除最后一张。未显示的文件不被删除，一次按压至多删除一张，旧任务不能重新显示已移除图片。
  - **整改记录**：新增 [session.rs](file:///D:/python-workspace/rustImageViewer/src/model/session.rs)（`DisplaySession`），修改 [mod.rs](file:///D:/python-workspace/rustImageViewer/src/model/mod.rs)、[mod.rs](file:///D:/python-workspace/rustImageViewer/src/folder/mod.rs)（`remove_path`）、[mod.rs](file:///D:/python-workspace/rustImageViewer/src/ui/mod.rs)、[canvas.rs](file:///D:/python-workspace/rustImageViewer/src/ui/canvas.rs)、[controls.rs](file:///D:/python-workspace/rustImageViewer/src/ui/controls.rs)。严格区分 `requested_path` 与 `displayed_path`，删除（键盘/工具栏统一入口）及复制图片/复制路径/资源管理器定位/设壁纸均通过 `actionable_displayed_path` 校验；过滤 `event.is_held`；删除和清空视图均递增 `load_generation` 使旧任务失效。
  - **验证命令与结果**：`cargo test --locked --offline` 通过（16/16，含 `model::session::tests` 全部 5 项可控假解码器与假回收站回归用例）。未覆盖：未在真实 GUI 窗口下模拟系统级长按键盘连发事件。

## 4. P1 — 内存、响应速度与渲染

### P1-01 缓存预算不限制解码峰值，动图全帧双份驻留【源码、估算】

- **位置**：`src/image_engine/decode.rs:144`、`:199`；`src/image_engine/mod.rs:25`、`:38`、`:61`、`:101`；`src/ui/mod.rs:335`。
- **原因**：GIF/WebP 全帧解码为 RGBA，随后全量复制为 BGRA。缓存只在插入完成后淘汰，且 `entries.len() > 1` 允许单个超大条目保留。预取也执行完整解码。
- **成本**：仅两份像素按 `宽 × 高 × 帧数 × 8` 字节计算。6000×4000 静态图约 183 MiB，12000×8000 约 732 MiB；1920×1080 的 120 帧动画约 **1.85 GiB**。均不含显存、原始文件、临时变换和并发任务。384 MiB 是缓存目标，不是进程内存上限。
- **建议**：解码前检查尺寸，按帧累计预算，限制并发与预取；超限时提供首帧、降采样预览或按需解码。限制长期重复存储，明确缓存与在途任务各自的预算。
- [x] **验收**：用可调小预算测试单条超限、累计超限、并发预取、取消与失败释放；记录大图和长动图的峰值内存，不依赖真实耗尽内存来验证。
  - **整改记录**：新增 [budget.rs](file:///D:/python-workspace/rustImageViewer/src/image_engine/budget.rs)（`DecodeBudget`、`InflightBudget`、RAII `BudgetPermit`、`compute_target_dimensions`），重构 [decode.rs](file:///D:/python-workspace/rustImageViewer/src/image_engine/decode.rs)、[mod.rs](file:///D:/python-workspace/rustImageViewer/src/image_engine/mod.rs)、[mod.rs](file:///D:/python-workspace/rustImageViewer/src/model/mod.rs) 及 UI 调用方。消除长期 RGBA+BGRA 双份像素存储（改用原地 `swap_rb_in_place` 单份 BGRA 驻留，剪贴板复制按需转换单帧，长期像素内存减半）；解码前读取尺寸并配置 `image::Limits` 硬峰值上限；静图超单图预算自动等比降采样预览，GIF/WebP 动图按帧累计预算并在超限时安全截断或降级首帧预览；`ImageCache` 严格拒绝单条超预算驻留并先淘汰再插入；`InflightBudget` 约束在途总字节与并发数并在失败/取消时通过 `Drop` 自动释放。
  - **峰值内存说明（默认预算）**：单图驻留上限 `128 MiB`（6000×4000 静态图仅单份 BGRA 约 `91.6 MiB`，较此前双份约 `183 MiB` 减半；12000×8000 约 `366 MiB` 原始像素解码后自动降采样至 `≤ 128 MiB` 驻留；1920×1080 动图按帧累计每帧 `~7.91 MiB`，最多加载 16 帧 ≈ `126.6 MiB`，不再产生 `1.85 GiB` 峰值）；LRU 缓存上限 `256 MiB`，在途总预算 `192 MiB`，预取单条上限 `48 MiB` 且并发上限 `1`。
  - **验证命令与结果**：`cargo test --locked --offline` 通过（20/20，含 `test_p1_01_static_image_over_single_budget_downsamples_and_preserves_orig_dims`、`test_p1_01_animated_gif_cumulative_frame_budget_caps_memory`、`test_p1_01_cache_strict_single_and_cumulative_budget`、`test_p1_01_inflight_budget_concurrency_prefetch_and_raii_release`）。未覆盖：未做真实百兆级/4K 动图实机 RSS 压测。

### P1-02 旋转和翻转在 UI 线程重建全部帧【源码】

- **位置**：`src/ui/mod.rs:426` 的 `rebuild_transformed_render` → `src/image_engine/mod.rs:38` 的 `build_render_image` → `src/image_engine/decode.rs:317` 的 `apply_transform`。
- **影响**：每次变换重新遍历像素、生成 BGRA 和新的 `RenderImage`，动图会处理所有帧。GPU 绘制不等于变换本身由 GPU 完成。
- **建议**：先移到后台并校验图片与变换版本，丢弃过期结果。再评估通过纹理坐标或矩阵变换避免重复上传，不要求优先重写渲染器。
- [x] **验收**：大图与动图连续旋转、镜像并快速翻页，界面仍能响应，最后显示方向、帧和复制内容一致，旧结果不覆盖新图。
  - **整改记录**：[session.rs](file:///D:/python-workspace/rustImageViewer/src/model/session.rs)（新增 `TransformTracker` / `TransformTicket`）、[mod.rs](file:///D:/python-workspace/rustImageViewer/src/ui/mod.rs)、[canvas.rs](file:///D:/python-workspace/rustImageViewer/src/ui/canvas.rs)、[titlebar.rs](file:///D:/python-workspace/rustImageViewer/src/ui/titlebar.rs)、[controls.rs](file:///D:/python-workspace/rustImageViewer/src/ui/controls.rs)、[info_panel.rs](file:///D:/python-workspace/rustImageViewer/src/ui/info_panel.rs)。将旋转与翻转的 `build_transformed_render` 移入 GPUI `background_executor` 异步执行，按 `(image_generation, transform_version)` 校验提交结果并丢弃过期产物；画布布局绑定 `applied_transform` 避免切换期间画面变形，回到原方向时 0ms 恢复 `base_render`；剪贴板复制基于 `desired_transform` 与当前帧实时生成一致像素。
  - **验证命令与结果**：`cargo test --locked --offline` 通过（22/22，含 `test_p1_02_consecutive_transforms_reject_stale_and_match_clipboard_copy` 与 `test_p1_02_page_switch_discards_old_image_transform_and_identity_is_instant`，覆盖多帧动图乱序完成、像素/帧/剪贴板一致性与快速切图丢弃旧结果）。未覆盖：未在真实大动图上做 GUI 帧率录屏压测。

### P1-03 超长图可能解码成功却显示空白【源码】

- **位置**：`src/image_engine/mod.rs:38`、`src/ui/canvas.rs:136`。锁定版本 `gpui 0.3.0` 的 `window.rs` 按原始帧尺寸上传；`gpui_renderer_d3d11 0.3.0` 的 `directx_atlas.rs` 将单边限制为 16384 像素。
- **触发**：打开 20000×1000 全景图或 1080×30000 长截图。缩小绘制区域不改变原始纹理尺寸，`let _ = window.paint_image(...)` 吞掉了分配错误。
- **建议**：短期生成等比例预览并保留原始尺寸，长期考虑可见区域分块。绘制失败应有明确反馈，避免逐帧重复报错。
- [x] **验收**：分别验证单边 16384 和 16385 的窄长图，横竖方向均覆盖；能够显示预览或明确报错，不静默空白。
  - **整改记录**：[budget.rs](file:///D:/python-workspace/rustImageViewer/src/image_engine/budget.rs)、[decode.rs](file:///D:/python-workspace/rustImageViewer/src/image_engine/decode.rs)、[canvas.rs](file:///D:/python-workspace/rustImageViewer/src/ui/canvas.rs)、[mod.rs](file:///D:/python-workspace/rustImageViewer/src/ui/mod.rs)、[info_panel.rs](file:///D:/python-workspace/rustImageViewer/src/ui/info_panel.rs)。核对 `gpui_renderer_d3d11 0.3.0` 确认 D3D11 单边精确上限为 `16384px`；单边超过 `16384px` 的横/竖超长图自动按等比例缩放至 `≤ 16384px` 预览纹理，并在 `ImageMetadata` 中保留真实原图尺寸及预览提示；[canvas.rs](file:///D:/python-workspace/rustImageViewer/src/ui/canvas.rs) 移除 `let _ = window.paint_image(...)`，改为通过 `window.defer` + `report_paint_error_once` 按 `ImageId` 去重展示明确绘制错误，杜绝静默空白与逐帧循环报错。
  - **验证命令与结果**：`cargo test --locked --offline` 通过（23/23，含 `test_p1_03_atlas_edge_16384_and_16385_both_orientations`，分别生成并端到端解码 16384×32、16385×32、32×16384、32×16385 PNG 校验原图尺寸与上传纹理尺寸）。未覆盖：未在实机 GPU 上人工打开 30000px 长截图目视核验。

### P1-04 前台加载和预取重复解码，旧目录任务继续回填【源码】

- **位置**：`src/ui/mod.rs:252` 的 `load_image` 与 `:335` 的 `schedule_prefetch`。
- **触发**：正在预取 B 时切到 B，前台未复用已有任务。切换目录后，已分离的旧预取任务仍可将结果写入缓存，挤出新目录图片。
- **建议**：按路径和文件版本共享在途请求；前台可提升优先级。限制并发，目录切换后取消或丢弃无效预取结果。优先复用 GPUI 后台执行器。
- [x] **验收**：使用计数解码器验证同一版本 B 只解码一次；切换目录后旧预取不挤占新缓存，失败后允许重试。
  - **整改记录**：新增 [loader.rs](file:///D:/python-workspace/rustImageViewer/src/image_engine/loader.rs)（`FileVersion`、`LoadKey`、`SharedJobHandle`、`LoadCoordinator`），更新 [mod.rs](file:///D:/python-workspace/rustImageViewer/src/image_engine/mod.rs)（`ImageCache` 改为按 `LoadKey` 索引并按路径覆盖旧版本）、[decode.rs](file:///D:/python-workspace/rustImageViewer/src/image_engine/decode.rs) 与 [mod.rs](file:///D:/python-workspace/rustImageViewer/src/ui/mod.rs)。前台切入正在预取的同版本路径直接复用在途解码并提升为 `Foreground`（若加入的预取因超大预取预算跳过，则前台自动按完整预算重试）；目录切换递增 `directory_epoch` 并清理已托管的 `prefetch_tasks`（不再 `.detach()` 孤儿预取回调），过期目录结果禁止写入缓存；失败后立即移出在途表，允许后续重试。
  - **验证命令与结果**：`cargo test --locked --offline` 通过（26/26，含 `test_p1_04_foreground_joins_inflight_prefetch_decodes_only_once`、`test_p1_04_directory_switch_drops_stale_prefetch_without_evicting_new_cache`、`test_p1_04_failed_decode_allows_clean_retry`）。未覆盖：未在实机超大目录跨盘快速切换下做并发压测。

## 5. P2 — 正确性与 Windows 集成

| 状态 / 编号 | 位置 | 问题及证据 | 修复方向与验收 |
| --- | --- | --- | --- |
| ☐ P2-01 | `src/image_engine/mod.rs:82`、`src/ui/mod.rs:268` | **实测**：外部覆盖同路径 SVG，缓存仍返回宽度 1280，重新解码为 800。 | 用原始修改时间、长度等校验文件版本，必要时强制刷新。重新打开和翻页返回都要看到新内容。 |
| ☐ P2-02 | `src/image_engine/decode.rs:243` | **实测**：纯 Arial 文字 SVG 的非透明像素数为 0，加载系统字体后为 34747。 | 初始化并共享字体库，避免每次扫描。用可用字体验证文本不为空；不将特定机器的像素数写死为断言。 |
| ☐ P2-03 | `src/model/mod.rs:103`、`:137` | **实测**：1000×12000 的图放入 640×440 窗口，5% 下限使绘制高度达到 600。 | 分离自动适应与手动缩放下限。完整显示并保留边距；从低于 5% 的适应比例开始滚轮缩放时不跳变。 |
| ☐ P2-04 | `src/model/mod.rs:120`、`src/ui/canvas.rs:115` | **源码**：图片像素直接用作 GPUI 逻辑像素，150% 系统缩放时 1000px 的图在 1:1 模式会占约 1500 个物理像素。 | 统一 DPI 换算，结合 `window.scale_factor()`。在 100%、150%、200% 及跨屏场景验证原图像素与屏幕像素一一对应。 |
| ☐ P2-05 | `src/main.rs:53`、`src/windows_integration/mod.rs:314`、`src/folder/mod.rs:218` | **源码**：从目录 B 转发相对路径，接收进程按目录 A 解析，同名文件可能打开错误。 | 发送端先转换绝对路径。用两个含不同同名图片的工作目录验证普通启动和单实例转发结果一致。 |
| ☐ P2-06 | `src/windows_integration/mod.rs:118`、`:199`、`src/ui/mod.rs:718` | **源码，工作区改动**：忽略关键注册表写入与注册函数的错误，仅成功启动设置页就提示注册成功。 | 传播关键错误，区分注册和打开设置的结果。模拟写入失败不显示成功。 |
| ☐ P2-07 | `scripts/install-default-viewer.ps1:16`、`.github/workflows/release.yml:39` | **源码，工作区改动**：脚本只查 `target`，发布包却将 EXE 放在解压根目录。 | 恢复便携版路径查找并保留显式路径优先级。在不含源码和 `target` 的解压目录验证路径选择，不写真实注册表。 |
| ☐ P2-08 | `src/config/mod.rs:80`、`:90` | **源码**：多窗口各自读取配置快照，整份写回覆盖另一窗口更改。 | 跨进程保护读改写，按变更字段合并并原子保存。两个窗口分别改主题和棋盘格，重启后两者都保留。 |
| ☐ P2-09 | `src/main.rs:67`、`src/config/mod.rs:16` | **源码**：启动读取宽高，但没有保存用户调整后的正常窗口尺寸。 | 若保留此功能，在关闭或防抖后保存正常窗口尺寸；最大化和全屏不污染恢复尺寸。 |
| ☐ P2-10 | `README.md:45`、`Cargo.toml`、`Cargo.lock` | **依赖元数据**：文档写 Rust 1.85+，锁定的 `rfd 0.18.0` 声明最低 1.92。 | 在 Windows 上用锁文件验证真实最低工具链，统一 README、包元数据和 CI；1.92 是已知下界，并非已经实测通过。 |

## 6. 验证记录与复查命令

审查环境：Windows、Rust 1.100.1、Windows PowerShell 5.1。原始基线格式检查通过；审查末次工作区检查见下表。之后仍有其他编辑，接手时请重新运行，不要把历史结果当作当前状态。

| 命令或检查 | 审查记录 |
| --- | --- |
| `cargo check --locked --offline --all-targets` | 通过 |
| `cargo test --locked --offline --all-targets` | 9 通过，0 失败 |
| `cargo clippy --locked --offline --all-targets` | 通过，11 条警告，主要为可合并条件、默认值初始化和冗余转换等 |
| `cargo clippy --locked --offline --all-targets -- -D warnings` | 严格检查未通过；与当前普通 Clippy 门槛不同 |
| `cargo fmt --all -- --check` | 工作区 `src/windows_integration/mod.rs` 有 3 处格式差异 |
| PowerShell `Parser.ParseFile` | 两个脚本均无语法错误，不代表执行安全 |
| 临时函数级对照样例 | 复现 P2-01、P2-02、P2-03，样例未加入仓库 |

本地依赖缓存不完整时可去掉 `--offline`，保留 `--locked`。本次没运行安装或卸载脚本、真实文件删除、完整 GUI 交互、显存或帧率压测。现有测试主要覆盖排序、扩展名、基础解码、旋转和缩放；优先补 P0 的隔离回归测试，再补 LRU、并发任务、损坏图、动图与 IPC。

### P0 → P1 整改后复查记录（2026-12-17）

- **完成状态**：P0-01、P0-02、P1-01、P1-02、P1-03、P1-04 全部整改完成并已勾选；其他会话已有改动（`.github/`、图标/版本资源、排序与日期分组等）完整保留。
- `cargo fmt --all -- --check`：通过（0 差异）。
- `cargo check --locked --offline --all-targets`：通过（0 警告，0 错误）。
- `cargo test --locked --offline --all-targets`：**26 通过，0 失败**（新增 P0-01/P0-02/P1-01/P1-02/P1-03/P1-04 共 16 项回归测试）。
- `cargo build --release --locked --offline`：通过，已重新生成 [lumina-viewer.exe](file:///D:/python-workspace/rustImageViewer/target/release/lumina-viewer.exe)。
- `scripts/install-default-viewer.ps1` 与 `scripts/uninstall-default-viewer.ps1`：PowerShell 5.1 语法解析 0 错误，隔离 HKCU 沙箱 2×安装 + 1×卸载验证通过。
- 注：`P2-01`~`P2-10` 留待后续专项验收（其中 P0/P1 整改已顺带铺垫了 `LoadKey` 文件版本缓存、注册错误传播与便携版 EXE 路径恢复）。

## 7. 建议分工与顺序

1. **Windows 注册与发布**：P0-01 → P2-06、P2-07。先保证不破坏共享信息，再统一注册入口与便携版路径。
2. **显示与文件操作**：P0-02 → P1-04、P2-01。先定义已显示图片、待加载路径、请求版本三者的关系，再处理预取和缓存。
3. **解码和画布**：P1-01 → P1-03、P1-02 → P2-02、P2-03、P2-04。先约束资源，再优化渲染与交互。
4. **启动和配置**：P2-05、P2-08、P2-09、P2-10。分别验证单实例、多窗口及干净环境构建。

多个会话并行时，`src/ui/mod.rs`、`src/windows_integration/mod.rs` 等共享文件指定一个会话负责整合，避免相互覆盖。暂不建议全面重构。回归行为固定后，优先将缓存与加载调度从 `ImageViewer` 分离，再按需要拆出动画、操作处理与 Windows 注册、IPC 模块。
