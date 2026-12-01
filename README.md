# SmartCut-Rust

SmartCut 是 Windows x64 桌面剪辑助手。导入视频，试听并选择人声轨，手动选段或复核自动建议，再导出 MP4、字幕和分轨音频。Rust 负责时间轴、媒体、队列和 SQLite，WPF 提供采用 iOS 风格分组与反馈的桌面界面。缺少模型时仍可手工出片。

## 开始使用

从 [GitHub Releases](https://github.com/YeziMoanan/SmartCut-Rust/releases) 下载 Windows x64 预览 ZIP，完整解压，双击 **一键补齐环境并启动.cmd**。启动器会检查 .NET 10 Desktop Runtime、FFmpeg 和 ffprobe，准备好后打开剪辑助手。需要切换版本时可使用随包提供的 `SmartCut.ps1` 安装和回退。应用内的“媒体工具”也可一键补齐环境，或选择自己的 FFmpeg 和 ffprobe。开发者可以从固定版本工具链直接运行。参见[使用指南](docs/使用指南.md)和[预览包说明](docs/Windows预览包.md)。

```powershell
cargo build --locked -p smartcut-cli -p smartcut-premiere
dotnet run --project desktop/SmartCut.Desktop/SmartCut.Desktop.csproj
```

## 可以做什么

| 工作 | 操作与结果 |
| --- | --- |
| 口播与录播 | 查看素材封面、音轨和低音量区间。可在模型卡下载或续传 large-v3 和 0.5B、4B、8B、14B 四档 GGUF，校验后选用。对人声轨运行本地 Whisper，按 15%–100% 目标生成候选，复听句段并锁定要保留的位置。[模型准备](docs/模型检查.md) |
| 语义与游戏 | 用 DeepSeek、智谱 GLM、自定义 API、本机 Ollama / LM Studio 或 GGUF 文件给整句排序。可保存配置、列出模型、试用并下载公开 GGUF。游戏模式可保护画面明显变化或人声停顿时辅助轨仍有活动的区间。已应用候选的删留理由和审片意见随修订保存。[AI 模型接入](docs/AI模型接入.md) · [语义排序](docs/语义排序.md) · [游戏与词表](docs/游戏与词表.md) |
| 批量与恢复 | 将已编辑计划或多个整段视频加入持久队列，调整顺序、取消、重试。从最近任务比较、恢复历史修订，配置证据预算并备份数据库。[缓存与恢复](docs/缓存与恢复.md) |
| 成片与字幕 | 导出硬切 MP4 与 SRT，独立导出简繁字幕和 ASS。可让背景声连续播放，逐轨导出 WAV，烧录字幕，添加曲库配乐或做镜头叠化。跨剪点的字幕按保留的完整词重新计时。[媒体验收](docs/媒体验收.md) |
| 迁移与剪辑偏好 | 导入旧版 v2 索引与适用设置。可用两份独立素材的人工标注训练、评估本地口播排序，采用后可随时停用。[偏好训练](docs/剪辑偏好.md) · [旧数据迁移](docs/旧版索引与设置.md) |
| Premiere | 在源序列中保存快照，生成可编辑硬切 XML。面板另存新工程，核对导入的剪点，可将双 SRT 导入项目箱。宿主版本与操作验收仍待完成。[Premiere 使用范围](docs/Premiere.md) |

## 验证进度

版本 `0.1.0` 提供可运行的 M1、M2 与 M3 预览功能。实际 FFmpeg 双轨输入在保留 [1,3)、[8,10) 后产生 4 秒、120 帧，10/50/100/200 段均产生预期的 600 帧。中文合成双轨已用本机 large-v3 完成冷、热缓存和换轨验证。Premiere 当前有 Rust 夹具和模拟宿主测试。真实长录播、人工剪辑质量、桌面交互和 Premiere 重开与重链接各有独立验收条件。[逐项功能清单](docs/功能清单.md) · [开发与测试](docs/开发文档.md)

Cargo、WPF、Python worker 和 Premiere 面板都在此独立仓库维护。构建预览包会生成 SHA-256、SBOM 和本机依赖清单。运行时和媒体工具按需下载到当前用户目录。本地语音识别和模型排序环境可分别选装，模型在模型卡中选择，Premiere 需单独安装。

[产品需求](docs/需求文档.md) · [五轮长片与语义验收](docs/长片与质量验收.md) · [CLI 与任务协议](docs/CLI协议.md) · [贡献指南](CONTRIBUTING.md)
