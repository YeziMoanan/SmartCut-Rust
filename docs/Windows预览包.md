# Windows 预览包

在 64 位 Windows 安装 .NET 10 Desktop Runtime 后，将整个 ZIP 解压到一个目录，打开 `SmartCut.Desktop.exe`。配置 FFmpeg、ffprobe 和可选模型的操作见[使用指南](使用指南.md)。Premiere 用户可从压缩包中的面板清单加载插件，步骤见 [Premiere 工程交付](Premiere.md)。ZIP 为未签名的预览版本。

可以先核对下载文件。下面的命令在 ZIP 及其同名 `.sha256` 文件所在目录运行。

```powershell
$archive = Get-Item 'SmartCut-*-win-x64-*.zip' | Select-Object -First 1
$expected = ((Get-Content -LiteralPath ($archive.FullName + '.sha256') -Raw) -split '\s+')[0]
(Get-FileHash -LiteralPath $archive.FullName -Algorithm SHA256).Hash -eq $expected
```

升级时把新版本解压到新的目录，保留使用过的版本和任务库备份。选择旧版本可再次运行对应目录中的程序，需要使用旧数据库时应配对恢复升级前的备份。移除软件时可删除解压目录，用户选择的素材、任务库及成片另行管理。

## 从已提交的源码构建

GitHub Actions 的 `Windows preview package` 在推送匹配 `v*-preview.*` 的标签或手动触发时运行。工作流按事件提交号在两个干净目录构建，哈希一致后上传 ZIP 和校验文件。在对应运行页的 Artifacts 中下载。此工作流使用仓库只读权限，GitHub Release 由维护者另行发布。

需要 PowerShell 7、Git、Python 3.11 或更高版本、仓库指定的 Rust 与 .NET SDK，以及 Visual Studio 的 x64 MSVC 工具。脚本从指定 Git 提交导出源码，在临时目录内构建 Rust Release、发布 WPF 并收集文件。

```powershell
pwsh -File scripts/package-windows.ps1 -VerifyReproducible
```

默认输出到 `artifacts/packages/`。用 `-Revision` 指定提交，用 `-OutputDirectory` 设置目的地。`-VerifyReproducible` 会在同一台机器的两个干净源码目录分别编译，要求 ZIP 的 SHA-256 完全相同。该检查采用相同的 SDK、编译器和 Python 压缩环境。

包内的 `package-manifest.json` 记录源码提交、工具版本、每个载荷文件的 SHA-256、四个 PE 文件的直接 DLL 依赖和外置运行时。`SBOM.cdx.json` 列出所用 Cargo 依赖图、内嵌 SQLite 版本及外置 .NET 框架。依赖许可证见 `licenses/`。FFmpeg、ffprobe、Python 包和模型由用户独立准备。构建会检查允许的可执行文件、嵌套归档文件头、已知 FF 媒体库名称、PE 依赖和构建机路径，并在写完 ZIP 后逐项重新计算哈希。
