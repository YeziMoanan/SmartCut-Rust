# Premiere 工程交付与旧计划导入

Rust 根据当前任务的保留段生成一条引用原素材的剪辑序列。Premiere 面板读取活动序列、核对快照并执行另存，副本保留原序列，同时增加可移动和修剪的 SmartCut 序列。文件桥只处理用户选择的本地文件夹。

## 从桌面计划生成工程

1. 在 Premiere 保存工程并激活源序列。通过 Adobe UXP Developer Tool 的 **Add Plugin** 选择本仓库的 `premiere/panel/manifest.json`，再选 **Load**。根据 Adobe API 版本声明，面板目标为 Premiere Pro 25.6 起的 Windows 桌面版。实际宿主版本验收待完成。
2. 打开 SmartCut 剪辑交付面板，点“保存序列快照”，保存为 `snapshot.json`。在 SmartCut 桌面为同一源文件完成选段并保存草稿。在 `list-jobs` 找到任务 ID。
3. 在 PowerShell 7 从仓库根目录运行以下命令，按实际任务、源文件和输出位置替换参数。媒体工具沿用 SmartCut 的配置。保留点需落在源帧边界，桌面毫秒舍入允许 0.5 ms 误差。

```powershell
cargo build --release -p smartcut-cli -p smartcut-premiere
$cli = '.\target\release\smartcut-cli.exe'
$bridge = '.\target\release\smartcut-premiere.exe'
& $cli list-jobs
& $cli load-plan --id '任务ID' | Set-Content -Encoding utf8 plan-envelope.json
& $cli probe --input 'D:\素材\口播.mp4' | Set-Content -Encoding utf8 probe.json
(Get-Content -Raw plan-envelope.json | ConvertFrom-Json).plan | ConvertTo-Json -Depth 20 | Set-Content -Encoding utf8 plan.json
& $cli subtitle-bundle --plan plan.json --directory captions
& $bridge prepare snapshot.json plan.json probe.json delivery captions/traditional.srt
```

   没有字幕时跳过 `subtitle-bundle`，并省略 `prepare` 最后一个参数。简体文件由共享 EditPlan 生成。繁体文件可来自字幕导出或人工校订，必须与计划逐条同时间。交付目录必须是一个尚不存在的目录。

4. 回到面板，点“检查交付文件夹”，选择 `delivery`。检查片段数量、字幕条数及省略条数，点“另存工程并导入剪辑序列”。面板在副本中核对每段的源文件、源入出点、成片入出点和轨道数量，保存后将字幕导入项目箱。选择所需语言，将 SRT 从项目箱拖到新序列时间零点。
5. 新工程位于 `delivery/Premiere delivery/SmartCut Edit.prproj`。重开副本，检查声音和字幕，再移动和延长一个片段。如果转移了素材，使用 Premiere 的 Link Media 指向原素材。运行 `smartcut-premiere verify-original delivery` 比对原工程、准备时的 SHA-256 和 `original-backup.prproj`。保存的原工程之后如有独立编辑，比对会正确报告变化。

## 支持矩阵与恢复

| 范围 | 行为 |
| --- | --- |
| 序列 | 本地已保存的单个工程，活动序列中仅一个视频片段，可有一段同步同源音频。单视频流、至多一个单声道或立体声音频流。可交付纯视频。 |
| 时间与画面 | 源素材和序列使用相同分辨率和恒定帧率。支持 24、25、30、48、50、60 及相应的 1000/1001 帧率。要求逐行、方形像素、媒体和序列零起始时间码。探测发现标称帧率与平均帧率不同时会拒绝。转码、代理、变形像素、交错、旋转及素材时间码需人工确认。 |
| 源入点 | 源 12 秒、片段源入点 10 秒、序列起点 5 秒会映射到原序列 7 秒。新序列从零开始，源素材区间决定可延长范围。交付目录的 `handoff.json` 给出源、原序列和新序列的逐段帧号。 |
| 宿主能力 | 支持另存、Final Cut Pro 7 XML 硬切序列及 SRT 项目项导入。禁用、静音、转场、倒放、变速、嵌套、多机位、异源或非同步布局在准备期间报告。滤镜、关键帧、调色、混音、标记保留在副本的原序列；硬切新序列仅引用源素材。 |
| 失败 | 准备阶段只在全新目录写文件，最后生成交付清单。准备或另存中断后可使用新目录重试。另存完成后如 XML 导入或核对失败，检查副本及 `sequence.xml`，可手动导入并逐段复核。个别 SRT 失败时，已保存的编辑序列仍可重开。 |

## 只读迁移旧版保留段

支持旧版 `smartcut.edit-plan` v1 的最终 `final_render_spans`。随仓库提供由旧版 `build_plan` 生成的合成夹具。工具用当前 `probe` 的素材位置、时长、文件大小与旧记录对照，并流式核对源素材 SHA-256。剪辑比例、导演配置、字幕、模型证据与训练状态需另行恢复或重算。导入命令输出已迁移字段和待重建项。旧索引、设置和词库仍待各自格式的公开样本与兼容验收。

```powershell
& $bridge import-legacy '旧版计划.json' probe.json imported-plan.json
& $cli save-plan --plan imported-plan.json
```

## 验证记录

运行 `cargo test --locked -p smartcut-premiere` 和 `node --test premiere/tests/host.test.js`。Rust 合同测试核对 12 秒→7 秒的映射、120 帧序列、音视频片段引用、备份哈希、字幕时间、写入冲突和旧记录身份。面板宿主桩覆盖序列变化、另存后活动路径不符、导入剪点变化、字幕失败及静音和倒放检查。

实际 Premiere 保存、重开、双字幕显示、移动、延长、重链接和轨道听感仍须在真实 Windows 宿主人工验收。记录 Premiere 版本、源格式、帧率、测过的音轨布局、原工程哈希和结果后，才能列入已测版本。

- [Adobe UXP Project API（saveAs、importFiles、save）](https://developer.adobe.com/premiere-pro/uxp/ppro-reference/classes/project/)
- [Adobe UXP Sequence API](https://developer.adobe.com/premiere-pro/uxp/ppro-reference/classes/sequence/)
- [Adobe UXP Premiere 示例面板](https://github.com/AdobeDocs/uxp-premiere-pro-samples)
