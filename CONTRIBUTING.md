# 贡献指南

请先阅读 docs/需求文档.md、docs/开发文档.md 和 docs/CLI协议.md。实现应对应一个可验证的用户结果，并注明支持范围和未覆盖的媒体条件。

## 本地检查

~~~powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
dotnet build desktop/SmartCut.Desktop/SmartCut.Desktop.csproj -c Release
~~~

涉及媒体导出时，提供可复现的合成素材或公开测试素材说明，并记录 FFmpeg/ffprobe 版本、输入轨道、预期/实际时长及产物校验结果。不要在仓库提交视频素材、模型权重、个人路径、API Key、SQLite 数据库或本地构建产物。

## 变更原则

- 领域时间轴不依赖 UI、FFmpeg 命令字符串或数据库实现。
- 桌面端不得直接写 SQLite；任务与设置由 Rust CLI/服务处理。
- 修改媒体计划时同时检查视频、全部交付音轨、SRT 和输出时长。
- 错误要有稳定错误码、用户可读原因和合理的恢复动作。
- 不引入捆绑 FFmpeg/ffprobe 的安装包依赖。
