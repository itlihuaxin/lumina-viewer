# 贡献指南 (Contributing to Lumina Image Viewer)

感谢你对 **Lumina Image Viewer** 的关注与支持！无论是反馈 Bug、提出新功能建议、完善文档，还是直接提交代码优化，都非常欢迎。

## 开发环境要求

- **操作系统**：Windows 10 / Windows 11（依赖 DirectX 11 与 Win32 API）
- **Rust 工具链**：Rust 1.85+（项目使用 Rust `edition = "2024"`），推荐使用 [rustup](https://rustup.rs/) 安装最新稳定版
- **C++ 构建工具**：Microsoft Visual Studio Build Tools（MSVC 工具链）

## 快速开始

```powershell
# 1. Fork 并在本地克隆你的仓库
git clone https://github.com/itlihuaxin/lumina-viewer.git
cd lumina-viewer

# 2. 开发模式运行（可附带图片或文件夹路径）
cargo run -- path\to\image.png

# 3. 编译 Release 版本
cargo build --release
```

## 代码结构概览

```text
src/
├── main.rs                 # 应用入口、命令行参数解析、单实例转发与窗口初始化
├── config/                 # 本地配置文件读写（主题、窗口尺寸、棋盘格等偏好）
├── folder/                 # 目录扫描、排序与图片列表管理
├── image_engine/           # 后台多线程解码、LRU 缓存、相邻预取、动图/SVG 与 EXIF 元数据
├── model/                  # 视图状态与核心数据模型
├── ui/                     # GPUI 界面组件（画布交互、自绘标题栏、悬浮控制栏、信息面板、主题）
└── windows_integration/    # 单实例命名管道 IPC、回收站、资源管理器定位、壁纸设置等 Win32 集成
scripts/
├── install-default-viewer.ps1    # HKCU 文件关联注册脚本（免管理员权限）
└── uninstall-default-viewer.ps1  # 卸载文件关联脚本
```

## 提交 Pull Request 流程

1. Fork 本仓库并从 `main` 拉取新分支（例如 `feat/avif-support` 或 `fix/exif-rotation`）。
2. 完成修改后，请在本地运行以下检查确保通过：
   ```powershell
   cargo fmt --check
   cargo clippy --all-targets
   cargo test
   ```
3. 提交清晰的 Commit 信息（推荐 [Conventional Commits](https://www.conventionalcommits.org/) 风格，如 `feat: ...`、`fix: ...`、`perf: ...`、`docs: ...`）。
4. 发起 Pull Request，并在描述中说明改动动机、实现方式及测试结果（UI 相关改动欢迎附截图或录屏）。

## 反馈问题与建议

- 发现 Bug 或崩溃：请通过 [Bug 反馈模板](https://github.com/itlihuaxin/lumina-viewer/issues/new?template=bug_report.yml) 提交，并尽量提供复现步骤与图片格式信息。
- 有新功能想法或优化建议：请通过 [功能建议模板](https://github.com/itlihuaxin/lumina-viewer/issues/new?template=feature_request.yml) 发起讨论。
