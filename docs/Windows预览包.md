# Windows 预览包

在 64 位 Windows 上将整个 ZIP 解压到同一个目录，双击 **一键补齐环境并启动.cmd**。它会检查已配置的工具，并在需要时为当前用户下载 .NET 10 桌面运行时、FFmpeg 和 ffprobe，校验通过后启动应用。已有系统级 .NET 10 Desktop Runtime 时，也可直接打开 `SmartCut.Desktop.exe`。配置 FFmpeg、ffprobe 和可选模型的操作见[使用指南](使用指南.md)。Premiere 用户可从压缩包中的面板清单加载插件，步骤见 [Premiere 工程交付](Premiere.md)。ZIP 为未签名的预览版本。

可以先核对下载文件。下面的命令在 ZIP 及其同名 `.sha256` 文件所在目录运行。

```powershell
$archive = Get-Item 'SmartCut-*-win-x64-*.zip' | Select-Object -First 1
$expected = ((Get-Content -LiteralPath ($archive.FullName + '.sha256') -Raw) -split '\s+')[0]
(Get-FileHash -LiteralPath $archive.FullName -Algorithm SHA256).Hash -eq $expected
```

## 安装、升级和回退

如需用一个入口启动、升级和回退，使用 ZIP 根目录中的 `SmartCut.ps1`。它适用于普通用户的 Windows PowerShell 5.1 或 PowerShell 7。将下载的 ZIP 和同名 `.zip.sha256` 放在同一目录，先按上面的命令核对哈希。从已核对的 ZIP 解压脚本，在脚本所在目录运行下列命令。将占位文件名替换为实际下载的文件。

```powershell
.\SmartCut.ps1 Install -Archive 'D:\Downloads\<首次下载的包>.zip'
$smartcut = Join-Path $env:LOCALAPPDATA 'Programs\SmartCut-Rust\SmartCut.ps1'
& $smartcut Status
& $smartcut Launch
```

应用安装在 `%LOCALAPPDATA%\Programs\SmartCut-Rust`，每个提交有独立目录。需要自定目录时，在首次安装时加 `-Root 'D:\我的软件\SmartCut'`，之后运行该目录里的 `SmartCut.ps1`。安装器检查 ZIP 的 SHA-256、包内每个文件的哈希和发布清单。也可以用 `-Sha256` 传入发布页上核实的 64 位摘要。同一个提交再次安装会报错并保留原文件。

```powershell
& $smartcut Install -Archive 'D:\Downloads\<新下载的包>.zip'
& $smartcut Rollback
& $smartcut Status
& $smartcut Launch
```

升级成功后，下次启动会使用新版本。回退会校验并切换至上次使用的版本，再次回退可以切回。已打开的应用请先保存并关闭。任务库默认在 `%LOCALAPPDATA%\SmartCut-Rust\state.db`。若新版本已升级数据库格式，回退到旧程序时请使用匹配的升级前备份。备份和恢复操作见[缓存与恢复](缓存与恢复.md)。

关闭应用后，运行 `& $smartcut Uninstall` 可移除已安装版本。卸载保留任务库、素材和成片。若在版本目录另存了个人文件，卸载会提示其位置，移出文件后再次运行即可。

## 从已提交的源码构建

GitHub Actions 的 `Windows preview package` 在推送匹配 `v*-preview.*` 的标签或手动触发时运行。工作流按事件提交号在两个干净目录构建，哈希一致后上传 ZIP 和校验文件。在对应运行页的 Artifacts 中下载。此工作流使用仓库只读权限，GitHub Release 由维护者另行发布。

需要 PowerShell 7、Git、Python 3.11 或更高版本、仓库指定的 Rust 与 .NET SDK，以及 Visual Studio 的 x64 MSVC 工具。脚本从指定 Git 提交导出源码，在临时目录内构建 Rust Release、发布 WPF 并收集文件。

```powershell
pwsh -File scripts/package-windows.ps1 -VerifyReproducible
```

默认输出到 `artifacts/packages/`。用 `-Revision` 指定提交，用 `-OutputDirectory` 设置目的地。`-VerifyReproducible` 会在同一台机器的两个干净源码目录分别编译，要求 ZIP 的 SHA-256 完全相同。该检查采用相同的 SDK、编译器和 Python 压缩环境。

在 Windows 上运行 `python scripts/verify-install.py --previous <旧版.zip> --update <新版.zip>` 可复验安装和回退。脚本使用临时用户目录，检查两个已安装 CLI、坏包拒绝、卸载重试及草稿数据库的逐字节一致性。

包内的 `package-manifest.json` 记录源码提交、工具版本、每个载荷文件的 SHA-256、四个 PE 文件的直接 DLL 依赖和外置运行时。`SBOM.cdx.json` 列出所用 Cargo 依赖图、内嵌 SQLite 版本及外置 .NET 框架。依赖许可证见 `licenses/`。基础环境及可选的语音识别、模型排序环境由补齐入口按需获取，模型权重通过应用中的模型卡管理。构建会检查允许的可执行文件、嵌套归档文件头、已知 FF 媒体库名称、PE 依赖和构建机路径，并在写完 ZIP 后逐项重新计算哈希。
