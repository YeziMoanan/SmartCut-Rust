# SmartCut-Rust

SmartCut-Rust 是面向 Windows 的桌面剪辑助手，按 SmartCut B 需求独立开发。项目使用 Rust 处理剪辑计划、媒体工作流和 SQLite 状态，以 C# WPF 提供单窗口界面。FFmpeg 与 ffprobe 由用户自行安装和配置；应用可以打开 FFmpeg 官方下载页面，不捆绑、静默下载或安装媒体工具，也不会修改系统 PATH。

## 当前版本

当前 Cargo workspace 版本为 `0.1.0`，属于可从源码运行的早期预览，尚未提供安装包。它已打通单素材手工剪辑流程：导入和本机预览视频、试听并单独选择分析音轨、选择交付音轨、编辑保留区间、手工录入字幕或从本地语音转写中选择片段、导出 MP4/SRT，并把剪辑草稿和工具设置存入 SQLite。未配置 AI 时可以使用手工流程。

### 已提供

- 一个 WPF 主窗口，含视频播放/拖动预览、支持拖入单个视频的预览区、素材信息（显示当前素材绝对路径）、区间和字幕编辑、最近任务及媒体工具设置；导入后会在后台生成或复用封面帧，供预览等待态及系统解码失败时使用；“数据与缓存”卡片显示状态目录、SQLite 数据库路径、缩略图缓存目录和占用，并提供更改、恢复默认和手动清理入口。
- Rust 领域核心以整数毫秒和左闭右开 `[start, end)` 区间验证剪辑计划并映射 SRT 时间。
- 音轨以 A1/A2 标记；每轨可试听播放头处起最多 5 秒的音频。试听分析轨独立于成片音轨选择，并随剪辑草稿保存。
- 可选本地语音转写。选定分析轨后，外部 FFmpeg 提取人声轨，faster-whisper 在本机 CPU 上生成带词级时间戳的结果。选择片段并点“加入选中字幕”才会修改草稿。首次使用需准备 Python 环境和模型，详见[使用指南](docs/使用指南.md#配置本地语音转写)。
- 使用外部 FFmpeg 输出 H.264 MP4；有交付音轨时使用 AAC。交付音轨默认全选，用户可按需选择，也可清空选择导出无音频的视频。导出始终要求 `libx264`，只有选择了音轨才要求 AAC。
- 通过 ffprobe 对输出进行范围有限的检查；先计算 MP4/SRT 的 SHA-256，再在目标目录内发布文件。计划、两条产物记录和最终任务状态在一个 SQLite 事务中提交；若事务失败，程序尝试删除已发布的文件。
- 在最近任务中重新加载已保存的剪辑计划；响应取消时清理临时文件并把任务设为 `cancelled`。只读素材可作为来源，应用不会复制或搬移源素材，也不会搬移 SQLite 数据库。

### 当前限制

- 只支持一次处理一个素材；语音转写支持本地 CPU。AI 选段、游戏模式、批量队列、BGM/转场、混音和字幕样式仍待开发。
- 保留区间由用户指定，转写结果作为字幕草稿的可选来源。字幕若跨剪切点或完全位于删除区间，会从 SRT 省略，CLI 返回结构化警告，桌面成功提示会列出；这类任务状态为 `completed_with_warnings`。字幕不会自动拆分。
- 导出视频编码固定为 H.264，含音频时音频编码固定为 AAC。源素材与剪辑计划时长按约一帧容差比较；输出时长按约两帧且至少 50 ms 容差比较。帧长按第一条视频轨的平均帧率估算，缺失时用 25 fps。还会核对所选音轨数量、顺序对应的声道数和采样率，但不验证信号身份、轨道同步、切点质量、画质或字幕语义。
- 封面 JPEG 和词级转写 JSON 分开缓存。可以更改和清理缩略图目录。转写缓存随实际数据库目录存放，更换导出目录或编辑保留段可复用。缓存配额、转写清理入口和自动回收仍待开发。
- 任务恢复保存的是计划草稿，不是可从任意渲染阶段续跑的检查点。正常响应取消时 Rust 会清理临时文件并更新为 `cancelled`；等待 15 秒仍未退出时桌面会强制终止进程树，此时清理和终态写入可能来不及完成。MP4/SRT 的文件系统发布与 SQLite 事务不能跨系统原子提交，断电仍可能留下不一致状态。
- 素材预览依赖 Windows 可用的媒体组件，预览成功不保证导出成功，反之亦然；FFmpeg 支持某种编码也不代表 WPF 预览组件支持它。
- 媒体工具诊断会检查 ffmpeg/ffprobe 的可用状态和版本，并尝试读取输出编码器清单。`capabilities.outputEncoders.checked` 与 `error` 区分检查成功和检查失败；`ready` 只有在检查成功且 `libx264`、AAC 均齐备时才为 true。导出要求 `libx264`，并仅在交付音轨非空时要求 AAC，缺项会在启动渲染前提示。CI 不安装真实 FFmpeg，也不覆盖用户所选 FFmpeg 构建的运行检查。没有正式安装包或自动更新器。FFmpeg/ffprobe 由用户单独安装，并在设置中分别选择可执行文件或其目录。

详细范围见[功能清单](docs/功能清单.md)，操作步骤见[使用指南](docs/使用指南.md)。尚未交付的 B 需求继续列在[需求文档](docs/需求文档.md)和[开发文档](docs/开发文档.md)的后续阶段中。

## 从源码运行

在 Windows 上安装仓库固定的 Rust `1.97.0`（含 `rustfmt`、`clippy`）、.NET SDK `10.0.301` 和 FFmpeg/ffprobe。`rust-toolchain.toml` 与 `global.json` 将本地 SDK 固定到这些版本，且 .NET 禁用 roll-forward；CI 也使用相同 Rust 与 .NET 版本。`Cargo.lock` 固定 Rust crate 依赖。固定 SDK 与依赖有助于重复构建，但并不锁定 Windows runner 镜像、外部 FFmpeg、硬件或产物签名。

```powershell
cargo build -p smartcut-cli
cargo run -p smartcut-cli -- --help
dotnet run --project desktop/SmartCut.Desktop/SmartCut.Desktop.csproj
```

桌面应用会从自身目录、上层 `target/debug`/`target/release` 查找 `smartcut-cli.exe`，也可用 `SMARTCUT_CLI` 环境变量指定 CLI 路径。应用首次启动后，在“媒体工具”设置中选择 `ffmpeg.exe` 与 `ffprobe.exe`。可以点击“打开 FFmpeg 官方下载页”访问下载说明，再由用户自行选择适合的 Windows 构建。

## 构建与验证范围

当前 GitHub Actions CI 使用 Windows runner，运行 `cargo fmt`、`cargo clippy`、Rust workspace 单元测试和 WPF Release 构建。Python 作业使用 Windows x64 / CPython 3.12 运行 worker 单元测试，安装锁定的 CPU 依赖并检查导入。CI 不下载模型或执行真实识别。它**不安装 FFmpeg、不启动桌面界面，也不运行真实媒体导入/导出集成测试**。协议文档描述 CLI 请求、响应、进度和取消消息；这些内容不等同于完整恢复测试或媒体质量验收。输出复核也仅限上面列出的结构和时长比较。完整边界见[开发文档](docs/开发文档.md#当前实现与验证边界)。

## 设计原则

- 一个主窗口、一套手工工作流，先保证时间轴、音轨和输出行为可见。
- Rust 是 SQLite 与剪辑计划的写入方；WPF 通过独立 CLI 进程调用 Rust。
- 错误在界面呈现并保留任务草稿；未经实现和验证的 AI 或高级能力不标成可用。
- 交互借鉴 iOS 的清晰层级和即时反馈，同时适配键盘、宽屏和桌面文件对话框。

## 目录

```text
crates/smartcut-core/      时间轴、剪辑计划与校验
crates/smartcut-store/     SQLite 任务、设置和产物记录
crates/smartcut-cli/       媒体探测、转写调度、导出和 WPF 调用接口
ai-worker/                 按需启动的本地语音识别、依赖和单元测试
desktop/SmartCut.Desktop/  WPF 桌面界面
docs/                      需求、开发、使用和协议文档
```

## 贡献

请先阅读[需求文档](docs/需求文档.md)、[开发文档](docs/开发文档.md)和[CLI 协议](docs/CLI协议.md)。本地可运行[双轨转写检查脚本](scripts/verify-asr.py)，需要已安装的中文桌面语音、模型和媒体工具。CI 尚未运行真实媒体集成测试。涉及 FFmpeg 导出时，请在变更说明中记录 FFmpeg/ffprobe 版本、素材轨道、计划与输出时长及复核方法。不要提交私人素材、数据库、构建产物、模型权重或密钥。

不使用模型时，也可在“声音区间”按所选音轨查找留白，并定位到源视频复听。操作见[使用指南](docs/使用指南.md)。
