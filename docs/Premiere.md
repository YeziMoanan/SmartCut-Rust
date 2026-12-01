# Premiere 工程交付与旧计划导入

Rust 根据当前任务的保留段生成一条引用原素材的剪辑序列。Premiere 面板读取活动序列、核对快照并执行另存，副本保留原序列，同时增加可移动和修剪的 SmartCut 序列。文件桥只处理用户选择的本地文件夹。

## 从桌面计划生成工程

1. 在 Premiere 保存工程并激活源序列。通过 Adobe UXP Developer Tool 的 **Add Plugin** 选择本仓库的 `premiere/panel/manifest.json`，再选 **Load**。根据 Adobe API 版本声明，面板目标为 Premiere Pro 25.6 起的 Windows 桌面版。实际宿主版本验收待完成。
2. 打开 SmartCut 剪辑交付面板，点“保存序列快照”，保存为 `snapshot.json`。在 SmartCut 桌面打开同一源文件，复核保留段和字幕。
3. 选择“成片与工程交付 → 准备 Premiere 可编辑工程”，选取序列快照和交付包的父目录。桌面会冻结草稿修订并读取素材的帧率和音轨，用它生成硬切 XML、备份及完整保留字幕的简繁 SRT。可以直接从草稿交付，无须先导出 MP4。剪点需落在源帧边界，允许桌面时间显示的 0.5 ms 舍入误差。
4. 回到面板，点“检查交付文件夹”，选择刚生成的 `SmartCut-Premiere-…` 交付文件夹。检查片段数量、字幕条数及省略条数，点“另存工程并导入剪辑序列”。面板在副本中核对每段的源文件、源入出点、成片入出点和轨道数量，保存后将字幕导入项目箱。选择所需语言，将 SRT 从项目箱拖到新序列时间零点。
5. 新工程位于交付文件夹中的 `Premiere delivery/SmartCut Edit.prproj`。重开副本，检查声音和字幕，再移动和延长一个片段。如果转移了素材，使用 Premiere 的 Link Media 指向原素材。运行 `smartcut-premiere verify-original delivery` 比对原工程、准备时的 SHA-256 和 `original-backup.prproj`。保存的原工程之后如有独立编辑，比对会正确报告变化。

从终端也可使用相同流程。用 `smartcut-cli list-jobs` 找到任务 ID，并用 `load-plan --id ID` 查到要交付的修订号。

```powershell
smartcut-cli premiere-prepare --id JOB_ID --revision 3 --snapshot snapshot.json --directory delivery
```

已有单独的快照、计划、探测结果或经人工校对的繁体 SRT 时，可运行 `smartcut-premiere prepare snapshot.json plan.json probe.json delivery [traditional.srt]`。独立命令把计划中的字幕原文写入 `simplified.srt`，繁体文件需与其逐条同时间。交付文件夹必须尚不存在。

## 在重开的工程中复核

打开交付副本，激活导入的 SmartCut 序列，在面板点“核对剪点和原素材”并选交付文件夹。面板会核对副本路径、素材在线状态、轨道数、每段的源入出点和输出入出点。成功时会显示序列名、片段数、总帧数及当前素材路径。此操作只读取宿主状态。改动过剪点的序列会报告与原来交付清单的差异。

转移了素材时，先通过 Premiere 的 Link Media 重链接，再点“核对剪点和已重链接的素材”，依次选择交付文件夹和替代素材。核对后播放片段确认视频和声音内容。脚本检查所选路径和剪点，真实宿主中的观感、混音和字幕仍需人工复核。

## 支持矩阵与恢复

| 范围 | 行为 |
| --- | --- |
| 序列 | 本地已保存的单个工程，活动序列中仅一个视频片段，可有一段同步同源音频。单视频流、至多一个单声道或立体声音频流。可交付纯视频。 |
| 时间与画面 | 源素材和序列使用相同分辨率和恒定帧率。支持 24、25、30、48、50、60 及相应的 1000/1001 帧率。要求逐行、方形像素、媒体和序列零起始时间码。探测发现标称帧率与平均帧率不同时会拒绝。转码、代理、变形像素、交错、旋转及素材时间码需人工确认。 |
| 源入点 | 源 12 秒、片段源入点 10 秒、序列起点 5 秒会映射到原序列 7 秒。新序列从零开始，源素材区间决定可延长范围。交付目录的 `handoff.json` 给出源、原序列和新序列的逐段帧号。 |
| 宿主能力 | 支持另存、Final Cut Pro 7 XML 硬切序列及 SRT 项目项导入。禁用、静音、转场、倒放、变速、嵌套、多机位、异源或非同步布局在准备期间报告。滤镜、关键帧、调色、混音、标记保留在副本的原序列；硬切新序列仅引用源素材。 |
| 失败 | 准备阶段只在全新目录写文件，最后生成交付清单。准备或另存中断后可使用新目录重试。另存完成后如 XML 导入或核对失败，检查副本及 `sequence.xml`，可手动导入并逐段复核。个别 SRT 失败时，已保存的编辑序列仍可重开。 |

## 只读迁移旧版保留段

支持旧版 `smartcut.edit-plan` v1 的最终 `final_render_spans`。随仓库提供由旧版 `build_plan` 生成的合成夹具。工具用当前 `probe` 的素材位置、时长、文件大小与旧记录对照，并流式核对源素材 SHA-256。剪辑比例、导演配置、字幕、模型证据与训练状态需另行恢复或重算。导入命令输出已迁移字段和待重建项。素材索引和剪辑偏好可从桌面侧栏导入，见[旧版索引与设置](旧版索引与设置.md)。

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
