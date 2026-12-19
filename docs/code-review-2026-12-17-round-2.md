# Lumina Image Viewer · 第二轮 P0/P1 复审

> **最新验收结论**见 [第三轮独立复审](code-review-2026-12-17-round-3.md)。本页保留第二轮发现和整改方的验证记录。

**2026-12-17 · 建议暂缓发布。** 复核 [首轮审查与整改记录](code-review-2026-12-17.md) 的六项验收条件。范围是 `7c8902a` 加本次本地工作区改动，含未跟踪的 `budget.rs`、`loader.rs` 和 `session.rs`。行号以本轮工作区为准。以下是审查结果，不是已执行的修复。

| 原编号 | 已确认的改进 | 复审结论 |
| --- | --- | --- |
| P0-01 | 共享键改用 CreateSubKey，已有不同名值的保留测试通过 | 同名 EXE 和卸载归属未保护，见 R2-03 |
| P0-02 | 常规加载、解码失败、长按 Delete 已拦截 | 画面和删除目标仍可能不一致，见 R2-01、R2-02 |
| P1-01 | 单份 BGRA、LRU 拒收超额条目、动图限制最终帧数 | 解码准入、峰值及取消回收未闭环，见 R2-04 至 R2-06 |
| P1-02 | 变换已移入后台，切图前创建的旧任务会被拒绝 | 切图后用旧图创建的新任务仍会提交，见 R2-01 |
| P1-03 | 16384/16385 双向边界测试通过；绘制错误有提示 | 尺寸处理通过函数级验证；失败态的文件操作见 R2-02，缩图峰值见 R2-06 |
| P1-04 | 相同版本的前台/预取可以共享任务，旧目录预取回填有检查 | 取消前台等待会遗留结果，见 R2-04；预取探测仍阻塞 UI，见 R2-07 |

## 发布阻断：显示内容与文件操作

### R2-01 · P0 · B 加载期间旋转 A，A 的画面可覆盖 B

- **位置**：`src/ui/mod.rs:689` 的 `load_image`、`src/ui/mod.rs:978` 的 `request_transform_change`、`src/ui/mod.rs:1030` 的结果提交、`src/model/session.rs:206` 的 `commit`。
- **时序**：A 已显示 → 切入未命中缓存的 B，代次已递增但 `active_image` 仍是 A → 按 R 或点击镜像，使用 A 的像素和 B 的代次创建任务 → B 加载完成 → A 的变换结果晚到。票据通过校验，`active_render` 变成 A，而标题、`active_image` 和删除目标是 B。这个顺序与 `src/model/session.rs:543` 的“先旋转再切图”测试不同。
- **函数级复现**：按上述顺序调用实际 `DisplaySession` 和 `TransformTracker`，旧像素对应的票据 `commit` 返回 `true`，`validate_delete` 返回 `Ok(B.png)`。未执行真实删除或模拟 GPU。
- **建议**：在统一变换入口拒绝加载中或显示路径不一致的请求。票据还应绑定源 `base_render.id`，提交时同时核对当前源与代次。换图时维持旧图和旧变换成对显示，避免把重置后的尺寸套给旧纹理。
- [x] **验收**：假解码器控制 B 完成时间，A、B 使用可区分的像素。覆盖 A 的旋转在 B 到达前、后完成两种顺序；同时断言画布、复制像素、标题和假回收站目标，不能只测代次。
  - **整改与验证**：已在 `src/model/session.rs` 中将 `TransformTicket` 绑定 `source_image_id: ImageId`，提供统一入口校验 `TransformTracker::request_checked`（在加载中、存在加载/绘制错误、源 `base_render.id` 或显示/请求/目录路径不一致时直接拒绝且不改动状态），并在 `commit` 中同时核对 `image_generation`、`displayed_base_image_id` 与 `transform_version`；`src/ui/mod.rs` 换图时维持旧图与旧变换/视口成对显示直至 `apply_loaded_image` 原子切换，被拒绝的后台变换纹理立即 `drop_image`。先以红测复现，修复后通过回归测试 `model::session::tests::test_r2_01_rotate_a_during_b_load_both_orders_preserves_canvas_clipboard_title_and_delete`（A 红 3×2 / B 蓝 4×2 区分像素，覆盖 B 到达前/后完成及伪造代次票据，同时断言画布像素与尺寸、剪贴板复制 RGBA、窗口标题和假回收站仅删 B）。

### R2-02 · P0 · GPU 绘制失败后，错误页仍能执行删除

- **位置**：`src/ui/canvas.rs:19`、`src/ui/canvas.rs:142`、`src/ui/mod.rs:472`、`src/ui/mod.rs:480`、`src/ui/mod.rs:1337`、`src/model/session.rs:74`。
- **源码**：解码成功即写入 `displayed_path`，绘制失败只设置独立的 `paint_error`。画布显示错误页，`active_image` 却仍存在，`session.load_error` 为空。Delete 直接调用 `session.delete_displayed`，不会检查绘制状态。只让工具栏变灰不够。
- **建议**：文件操作共用同一个可操作性判定，至少在当前渲染失败时禁用；延迟回调先核对当前 `ImageId`。更稳妥的是在当前渲染首次成功后才允许破坏性操作。
- [x] **验收**：注入首帧绘制失败，键盘与按钮都不得调用假回收站；旧图的延迟报错不得遮盖已正常绘制的新图。
  - **整改与验证**：已在 `src/model/session.rs` 中将 `PaintStatus`（`None` / `Pending(ImageId)` / `Painted(ImageId)` / `Failed { image_id, error }`）与 `active_render_id` 纳入 `DisplaySession` 统一管理；`actionable_displayed_path` 与 `validate_delete`（键盘 Delete 与工具栏按钮共用）要求当前 `active_render_id` 至少确认一次首次 GPU 绘制成功（`Painted`），未确认（`PaintPending`）或绘制失败（`PaintFailed`）均拦截删除与文件操作；`mark_paint_succeeded` / `mark_paint_failed` 严格校验 `active_render_id == Some(image_id)` 以丢弃旧图延迟回调；`src/ui/canvas.rs` 在 `paint_image` 首次成功/失败时通过 `window.defer` 上报。先以红测复现，修复后通过回归测试 `model::session::tests::test_r2_02_paint_failure_blocks_keyboard_and_button_delete_and_ignores_stale_error`。

## 注册表归属

### R2-03 · P0 · 同名程序注册可被覆盖，卸载可删除非自有子树

- **位置**：`scripts/install-default-viewer.ps1:94`、`scripts/uninstall-default-viewer.ps1:62`、`scripts/uninstall-default-viewer.ps1:86`、`src/windows_integration/mod.rs:294`、`src/windows_integration/mod.rs:312`。
- **源码**：便携版若改名为 `viewer.exe`，而另一应用已用此名注册，脚本和应用内注册都会改写同一 `Applications` 项的打开命令。卸载脚本仅根据传入的 `-ExePath` 或 ProgID 命令取文件名，未经归属校验便递归删除该项。Rust 测试的卸载辅助函数使用固定文件名，不能证明发布脚本对改名场景安全。
- **建议**：两个注册入口先检查既有命令及安装归属，冲突时保留第三方信息；卸载依据自有安装记录和当前值逐项移除，无法确认归属则跳过。迁移时清理旧路径的自有 MuiCache 值。
- [x] **验收**：仅在隔离测试根中预置同名不同路径的第三方程序、额外属性和子键。覆盖改名安装、未安装即误传路径卸载、安装后打开命令被其他程序接管及路径迁移，第三方数据必须完整保留。
  - **整改与验证**：已在 `src/windows_integration/mod.rs`、`scripts/install-default-viewer.ps1` 与 `scripts/uninstall-default-viewer.ps1` 中落地统一的 `Software\LuminaViewer\InstallState`（记录 `InstalledExePath` / `InstalledExeName` / `OwnedApplicationsKey`）与 `LuminaOwner` 归属校验机制：安装前检查 `Applications\<ExeName>` 既有打开命令与归属，与第三方冲突时完全跳过写入并保留第三方键；路径/改名迁移时仅清理旧路径的自有 `MuiCache` 与自有旧 `Applications` 键；卸载严格依据自有安装记录并复核当前 `shell\open\command` 归属，仅逐值清理自有项并自底向上删除已空子键（彻底杜绝递归删除非自有子树）。先以红测复现，修复后通过 Rust 隔离测试 `windows_integration::tests::test_r2_03_same_basename_conflict_takeover_and_migration_preserve_third_party` 与真实 PowerShell 隔离 HKCU 沙箱全四场景（Case A/B/C/D 全部 PASS）。

## 任务生命周期与内存

### R2-04 · P1 · 前台等待被取消后，已完成结果留在在途表

- **位置**：`src/ui/mod.rs:742`、`src/ui/mod.rs:748`、`src/ui/mod.rs:774`、`src/image_engine/loader.rs:95`、`src/image_engine/loader.rs:178`、`src/image_engine/loader.rs:189`、`src/image_engine/loader.rs:237`。
- **原因**：独立前台解码用 `detach` 继续运行，但 `finish` 在可被下一次未命中加载替换的 `load_task` 中。等待任务取消后，生产者仍把结果写进共享状态。协调器持有强引用，目录切换及待机均保留前台条目，LRU 管不到这些像素。旧失败结果也可能被下一次请求复用。
- **函数级复现**：对 24 个不同键分别申请前台任务，丢弃等待句柄，再完成生产者，每个结果仅用 4096 字节。调用 `set_directory` 和 `invalidate_prefetches` 后，弱引用仍有 **24/24** 可升级；释放协调器后为 **0/24**。现有失败重试测试显式调用 `finish`，跳过了取消分支。
- **建议**：让生产任务或独立的完成回调负责清理，不能依赖最后一个 UI 等待者；清理需核对任务身份，避免旧结果删除同键新任务。
- [x] **验收**：连续切过未缓存的慢图、切目录、进入待机，等待全部生产者结束，断言无孤立在途项，未入缓存的像素可回收；临时失败后第一次重试就能重新解码。
  - **整改与验证**：已重构 `src/image_engine/loader.rs`，为每个解码任务分配唯一递增 `job_id`，在途表改为 `Arc<Mutex<InflightMap<T>>>` 且 `InflightEntry` 仅持有 `Weak<Mutex<SharedJobState<T>>>`；由生产者 `SharedJobCompleter::complete` 与 `Drop` 负责按 `(key, job_id)` 身份围栏清理在途项，并在 `active_waiters == 0` 时直接丢弃像素结果不再驻留。先以红测复现 24/24 像素泄漏，修复后通过 `image_engine::loader::tests::test_r2_04_cancelled_foreground_waiters_release_pixels_and_identity_fences_cleanup`（0/24 泄漏、0 孤立在途项、临时失败首次重试立即重新解码、旧任务晚到不删同键新任务）。

### R2-05 · P1 · 前台解码拿不到预算仍会执行

- **位置**：`src/ui/mod.rs:734`、`src/ui/mod.rs:763`、`src/main.rs:77`、`src/image_engine/budget.rs:131`。
- **证据**：默认总预算 192 MiB，持有一笔 128 MiB 许可时再申请 128 MiB，实际返回拒绝。普通前台和预取升级重试两处都用 `.ok()` 丢弃拒绝原因，下一行照常解码。启动预解码也未经过共享许可。记账数不等于真实运行任务数。
- **建议**：所有入口拿到许可后才能调用解码器。前台异步排队或取消过时请求，预取可放弃。分帧、扩容和临时缓冲按实际分配提前预留。
- [x] **验收**：使用带计数器和屏障的假解码器，预算耗尽时下一任务不能进入解码函数。覆盖普通加载、预取升级重试、启动预加载以及取消和失败；验证真实并发而不只验证许可计数。
  - **整改与验证**：已在 `src/image_engine/budget.rs` 新增事件驱动异步等待队列（`acquire_foreground_async`、`try_acquire_foreground_or_wait`、`unregister_waiter`）及线程阻塞准入（`acquire_blocking` + `Condvar`），许可释放或缩减时立即唤醒等待者；在 `src/image_engine/loader.rs` 封装统一受限执行器 `run_foreground_job`（含 `acquire_budget_or_cancel`，UI 取消等待时立刻退出不进解码器）、`run_foreground_retry` 与 `run_blocking_preload`；`src/main.rs` 创建唯一共享 `InflightBudget` 同时注入 T=0ms 启动预解码线程与 `ImageViewer`，`src/ui/mod.rs` 移除全部 `.ok()` 绕过。通过带真实线程屏障与活跃解码计数器的回归测试 `image_engine::loader::tests::test_r2_05_budget_exhaustion_blocks_real_decoder_entry_across_all_paths`（覆盖普通前台排队、等待期取消不进解码器、启动预加载共享预算及失败释放、预取升级重试，实测 `max_in_decoder == 1` 且结束时 `active_bytes == 0`）。

### R2-06 · P1 · 解码回退绕过限制，缩放工作区未计入峰值

- **位置**：`src/image_engine/decode.rs:146`、`src/image_engine/decode.rs:175`、`src/image_engine/decode.rs:224`、`src/image_engine/decode.rs:294`、`src/image_engine/decode.rs:425`。
- **实测**：设置 1 MiB 解码上限，用 512×512、每通道 16 位的 RGBA PNG。源像素需 2 MiB，按 4 字节/像素预估仅 1 MiB。受限 `ImageReader` 返回 `InsufficientMemory`，项目 `LoadedImage::load_from_path_with_budget` 却成功返回宽度 512。原因是任意解码错误都会改用未继承自定义限制的便捷函数。
- **静态估算，不是实测 RSS**：锁定的 `image 0.25.10` 在 `imageops/sample.rs:1015` 先按原宽和目标高分配 RGBA32F 中间图。16385×2048 RGBA8 缩至 16384×2048 时，临时图约 512 MiB，加上源图和输出约 768 MiB。动图则先解码下一帧再检查累计上限，最终驻留量不能代表峰值。
- **建议**：保留限制类错误，只有格式识别失败才使用同等限制回退；依据解码器真实输出字节数预检。提前核算源图、合成画布、下一帧、临时工作区和输出，超限时使用有界缩放或明确拒绝。
- [x] **验收**：上述小图应在分配超限前失败；小预算覆盖高位深、窄长图缩放、多帧截断和格式回退，分开报告驻留量、在途预留和实测峰值。
  - **整改与验证**：已在 `src/image_engine/decode.rs` 修复全部四点：① 移除无限制回退函数，新增 `open_limited_decoder` 严格保留 `ImageError::Limits`（仅在格式识别失败时以同等 `Limits` 按扩展名回退），且取消 `max_alloc` 向上钳制到 1 MiB；② 改为基于 `decoder.total_bytes()` 核算真实位深源像素与完整转换/旋转峰值后再分配，`estimate_decoded_frame_bytes` 同步计入真实位深；③ 新增零 2D 工作区有界缩放器 `resize_dynamic_to_rgba8_bounded` / `resize_rgba8_bounded`（消除 `imageops::resize` 的 `orig_w × dst_h × 16` RGBA32F 中间缓冲），且先缩图再做 EXIF 方向校正；④ GIF/WebP 动图设置 `decoder.set_limits` 并在 `next()` 解码下一帧前依据画布+下一帧峰值与零分配块头扫描提前截断。先以 512×512 RGBA16 红测复现绕过，修复后通过 `image_engine::decode::tests::test_r2_06_limits_high_bit_depth_bounded_resize_anim_truncation_and_format_fallback`（配合 `src/main.rs` 仅测试态 `alloc_probe` 全局堆峰值探针实测）：
    - 512×512 16-bit PNG（2 MiB）在 1 MiB 上限下解码前拒绝：实测线程堆峰值 **163,157 B**（2 MiB 像素从未分配）；伪装 `.jpg` 同图拒绝峰值 **163,162 B**；
    - 2049×64 → 1024×32 窄长图缩放（768 KiB 峰值上限）：驻留 **131,072 B**、在途预留 **262,144 B**、缩放工作区 **0 B**、像素峰值 **655,616 B**、实测总堆峰值 **810,057 B**（远低于原 `imageops::resize` >1.7 MiB）；
    - 10 帧 40×40 GIF 峰值截断为 3 帧（26,000 B 上限）：驻留 **19,200 B**、在途预留 **6,400 B**、像素峰值 **25,600 B**、实测总堆峰值 **66,151 B**；
    - 无魔数 `.tga` 扩展名回退：32×32 成功（驻留 **4,096 B**、预留 **4,096 B**、实测堆峰值 **4,313 B**），512×512 超 512 KiB 限额拒绝（实测堆峰值 **18,492 B**）。

## 响应速度

### R2-07 · P2 · 后台预取前仍在 UI 线程同步读文件头

- **位置**：`src/ui/mod.rs:857`、`src/ui/mod.rs:861`、`src/image_engine/loader.rs:20`、`src/image_engine/decode.rs:49`。
- **源码**：`schedule_prefetch` 在派发后台任务前执行 `fs::metadata` 和 `ImageReader::open(...).into_dimensions()`。慢盘或网络目录中，相邻文件的 I/O 可阻塞当前图的 UI 更新。未实测延迟。
- [x] **验收**：将探测放到受限后台任务，回到 UI 时校验目录代次。用延迟文件头读取验证当前画面、键盘和鼠标不必等待预取。
  - **整改与验证**：已在 `src/image_engine/loader.rs` 中将 `directory_epoch` 升级为 `Arc<AtomicU64>` 并提供 `PrefetchCoordinatorHandle` 与 `run_prefetched_probe_and_decode`，在 `src/image_engine/mod.rs` 新增零 I/O 内存查重 `ImageCache::contains_path`；`src/ui/mod.rs` 的 `schedule_prefetch` 改为仅做纯内存查重（按 `PathBuf` 管理受限 `prefetch_tasks`），将 `fs::metadata`（`LoadKey::from_path`）与文件头尺寸探测（`estimate_decoded_frame_bytes`）全部移入受限后台任务并在探测前后及回写 UI 缓存前三重校验 `directory_epoch`。通过回归测试 `image_engine::loader::tests::test_r2_07_delayed_header_probe_never_blocks_ui_and_fences_directory_epoch`（模拟 120 ms 慢盘文件头探测，验证 UI 派发与目录切换均不等待、旧目录探测完成后未占预算且未进解码器）。

## 验证范围与交接

- Windows，Rust 1.100.1。`cargo fmt --all -- --check`、`cargo check --locked --offline --all-targets`、`git diff --check` 通过。`cargo test --locked --offline --all-targets`：**27 通过，0 失败**，包括 Rust 的隔离注册表测试。
- `cargo clippy --locked --offline --all-targets` 通过，普通目标 22 条警告，测试目标共 24 条（含 22 条重复）；加 `-- -D warnings` 未通过。两份 PowerShell 脚本语法解析无误。
- 本轮小样例直接调用项目状态机、协调器、预算与解码函数，临时文件已清理。未执行真实文件删除、PowerShell 安装卸载、GPU 故障注入、实机 GUI 连续操作或大内存 RSS 压测。
- 建议分工：一个会话负责 R2-01/02，另一个负责 R2-03；R2-04/05 统一设计任务清理和准入，R2-06 单独补解码边界。涉及 `src/ui/mod.rs` 的变更指定一个整合者。先补对应失败用例，再修复并记录复查结果。

## 第二轮整改验收汇总（2026-12-17）

- **状态**：R2-01 至 R2-07（3 项 P0 + 3 项 P1 + 1 项 P2）全部完成先复现（红测）→ 修复 → 回归验证（绿测），未覆盖其他会话改动。
- **验证命令与结果**：
  - `cargo fmt --all -- --check`：通过
  - `cargo check --locked --offline --all-targets`：通过（**0 警告**）
  - `cargo test --locked --offline --all-targets`：**34 通过，0 失败**（新增 R2-01 至 R2-07 全部专项回归测试，含仅测试态全局堆峰值探针实测）
  - PowerShell 隔离 HKCU 沙箱脚本实测（`install-default-viewer.ps1` + `uninstall-default-viewer.ps1`）：Case A（未安装误传路径卸载）、Case B（改名冲突安装与卸载）、Case C（安装后被第三方接管）、Case D（路径/改名迁移 MuiCache 清理 + 保留第三方附加属性/子键的手术式卸载）**全部 PASS**
  - `cargo build --release --locked --offline`：通过（0 警告）
  - `git diff --check`：通过
