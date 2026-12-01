# 桌面与 Rust CLI 协议

WPF 创建当前 Windows 用户可访问的命名管道，启动 Rust CLI 并发送单次任务请求。CLI 也接受下面的命令行参数。两种入口共用分发与校验。进度由 stdout 返回，长任务可由 stdin 取消。SQLite 写入由 Rust 完成。

## 命令

| 命令 | 用途 |
| --- | --- |
| `get-tools --json` | 返回 SQLite 中显式配置的 ffmpeg、ffprobe 路径，未设置时为 null。首次启动可用此命令读取已有设置。 |
| diagnostics --json [--ffmpeg PATH] [--ffprobe PATH] | 返回 ffmpeg/ffprobe 的可用状态、路径和版本，并检查 H.264/libx264 与 AAC 输出编码器；路径可以是工具文件或工具目录 |
| probe --input FILE --json [--ffprobe PATH] | 探测视频及所有音轨 |
| thumbnail --input FILE --time-ms N [--width PX] [--height PX] --json [--ffmpeg PATH] | 从视频抽取封面帧并写入或复用本地缩略图缓存 |
| audio-preview --input FILE --stream-index N --start-ms N [--duration-ms N] --json [--ffmpeg PATH] [--ffprobe PATH] | 按 ffprobe 全局流索引提取短试听；时长限 1–5000 毫秒，输出 48 kHz、双声道、16 位 PCM WAV 到系统临时目录。取消通过 stdin 的 `cancel` 命令发送 |
| `set-asr-config --model-dir PATH --python PATH --json` 或 `set-asr-config --default --json` | 将本地模型目录和解释器保存到 SQLite。单独传 `--python PATH` 会保留已配置的模型目录，`--default` 清空这两项设置 |
| `set-rank-python --python PATH --json` | 保存本地模型排序解释器。桌面下次启动时通过诊断中的 `rankPythonPath` 恢复。 |
| `get-asr-config --json` | 返回 `asrConfig.modelDirectory`、`asrConfig.pythonPath`，未配置的值为 `null` |
| `inspect-asr-model --model-dir PATH --json` | 仅检查显式目录的离线 ASR 文件名和大小，返回逐文件状态、已找到的必需文件字节数和固定 large-v3 下载参考；不加载模型或下载文件。[字段与示例](模型检查.md#命令行) |
| `inspect-asr-model --prepare PROFILE --directory DIR --json` | 从 `large-v3`、`qwen-0.5b`、`qwen-4b`、`qwen-8b`、`qwen-14b` 中选择档位，在指定父目录下载或续传固定版本，逐文件校验 SHA-256。`--rank-catalog true` 列出实际文件、字节数与修订。 |
| `transcribe --input FILE --stream-index N [--job-id ID] [--model-dir PATH] [--python PATH] [--language CODE] [--cache-only] [--ffmpeg PATH] [--ffprobe PATH] --json` | 转写一个全局音频流。可关联已存在的任务，返回词级转写 JSON 路径或复用缓存 |
| set-cache --directory PATH --json；set-cache --default --json | 保存自定义缩略图目录，或恢复默认目录。自定义目录必须已存在 |
| clear-thumbnails --json | 只清理当前缓存目录顶层文件名符合 64 位十六进制缓存键的 JPG 文件，并返回删除数与释放字节数 |
| `suggest-plan --request FILE --json` | 根据句段、明确允许省略的低音量区间及人工保护返回口播候选，不写入剪辑计划 |
| `save-plan --plan FILE [--expected-revision N] --json` | 验证并保存任务草稿。期望修订不匹配时返回冲突。 |
| list-jobs --json | 返回最近任务 |
| `load-plan --id JOB_ID [--revision N] --json` | 返回当前或指定历史修订的剪辑计划 |
| `plan-history --id JOB_ID [--before N]` | 按修订号倒序返回最多 50 个 `revisions`。把上一页最后一个修订号用作下一页的 `--before`，游标本身不重复返回。 |
| `restore-revision --id JOB_ID --revision N --expected-revision HEAD` | 把指定修订的内容保存为当前草稿，返回 `restoredFrom` 和 `revision`。当两版内容相同会复用当前修订。期望版本过期会返回冲突。 |
| `legacy-migrate --action inspect或import --kind index或settings --file FILE` | 扫描旧版字段、预览映射再导入。写入时须携带预览的 `--sha256`。[迁移示例](旧版索引与设置.md) |
| `suggest-plan --preference identify或label或train或adopt或disable或forget或status` | 本机标注、独立评估与采用的字段及示例见[剪辑偏好](剪辑偏好.md)。 |
| set-tools --ffmpeg PATH --ffprobe PATH --json | 由 Rust 将工具路径保存到 SQLite |
| export --plan FILE --json [--ffmpeg PATH] [--ffprobe PATH] | 先按计划检查输出所需编码器，再生成 MP4/SRT、复核并登记产物；始终要求 H.264/libx264，仅当交付音轨非空时要求 AAC |
| `analyze-audio --input FILE --stream-index N [--threshold-db -45] [--minimum-ms 500]` | 返回所选音轨的低音量区间。 |
| `suggest-plan --scene-input VIDEO` / `suggest-plan --proofread FILE` | 保护显著画面变化或预览逐行术语替换，协议样例见[游戏与词表](游戏与词表.md)。 |
| `queue --action add --plan FILE` / `add-source --input VIDEO --output MP4` | 两种 action 分别冻结计划或导入整段视频。路径须使用绝对路径。 |
| `queue --action list` / `run` / `up/down/cancel/retry --id QUEUE_ID` | 管理持久队列和串行导出，返回任务记录或结果。每次调用都须传 `--action`。 |
| `events-after --id JOB_ID [--sequence N]` | 读取序号 N 后的状态事件，一次最多 500 项。 |
| `recover-outputs --id JOB_ID [--action check或discard]` | 默认核对暂存或已发布的成片和字幕，补发缺项并登记状态。选择 `discard` 可放弃待发布记录，保留已有交付文件。 |
| `subtitle-styles --style-file FILE` | 只读检查旧单样式或命名样式库。每项返回名称、实际映射值、采用默认值的字段及忽略原因。 |
| `subtitle-bundle --plan FILE --directory NEW_DIR [--font-size 48 或 --style-file FILE --style-name NAME]` | 使用计划独立输出简繁 SRT 和 ASS。默认样式支持 12–120 号字。旧文件只含一个样式时可省略名称。导入时返回 style 并在新目录保存 style-report.json。 |
| `delivery --id JOB_ID --directory NEW_DIR [--stems true] [--burn true] [--fade true 或 --overlap-ms 400] [--normalize true] [--bgm FILE] [--bgm-db -18]` | 对经哈希验证的成片导出分轨、烧录、转场、混音或响度处理。镜头叠化按新时长输出 MP4、重定时字幕及所选分轨。 |
| `cache --action status/prune/clear` / `set --mib N` / `backup --file FILE` / `restore --file FILE --destination NEW_DB` | 每次选择一个 action，管理 PCM 与转写预算、清理及数据库备份。具体命令见[缓存与恢复](缓存与恢复.md)。 |
| `pipe --name smartcut-32位十六进制编号` | 连接由桌面建立的单请求命名管道。握手格式见下文。 |


`audio-preview` 的成功响应包含 `preview.path`（由 CLI 在系统临时目录创建）、`streamIndex`、`startMs` 和实际 `durationMs`。WPF 播放完成或停止后删除该文件；调用方也可通过 stdin 写入 `cancel` 请求取消 FFmpeg。CLI 在解码前用 ffprobe 校验流索引及音轨类型，不接受目录外输出路径。

FFmpeg/ffprobe 路径命令行参数优先级高于 SQLite 设置，再回退到当前进程的 PATH。SmartCut 不修改系统 PATH。`diagnostics` 的 `storage` 包含 `stateDirectory`、`databasePath`、`cacheDirectory`、`cacheBytes`、`cacheImplemented`、`implementedKinds`、`cacheError` 和 `error`。当前 `cacheImplemented` 为 `true`，但 `implementedKinds` 仅含 `thumbnail`；缓存目录默认为 `%LOCALAPPDATA%/SmartCut-Rust/cache/thumbnails`，没有 `LOCALAPPDATA` 时使用当前工作目录下 `local-data/cache/thumbnails`。`cacheBytes` 只统计命名为 64 位十六进制 SHA-256 且 JPEG 首尾标记有效的缓存文件，不计临时文件。缓存目录尚未创建时返回 0 和 `cache_directory_missing`，这是空缓存状态；其他读取错误会通过 `{code,message}` 返回。`thumbnail` 成功响应还会在顶层返回 `cacheDirectory`、`cacheBytes` 和 `cacheError`，以及 `thumbnail.path`、`cacheHit` 和 `sizeBytes`。缓存键基于素材规范路径、文件大小、修改时间、抽帧毫秒、输出尺寸和 FFmpeg 版本；不会对源视频全文计算哈希。素材绝对路径由桌面在导入后显示，不属于 diagnostics 响应。应用读取源素材，不复制或搬移素材文件，也不搬移数据库。`diagnostics` 的 `capabilities.outputEncoders` 返回 `checked`、`error`、`h264Libx264`、`aac` 和 `ready`。`checked` 表示能否读取所选 FFmpeg 的编码器清单，检查失败时 `error` 给出原因，不能据此断言编码器缺失；`ready` 仅在检查成功且 `libx264`、AAC 都齐备时为 true。`export` 根据计划选择的交付音轨，在创建临时产物和启动渲染前检查编码器：始终要求 `libx264`，仅在输出音轨非空时要求 AAC；缺项时返回错误。

`set-cache --directory PATH` 将规范化后的已存在目录保存到 SQLite；该设置只对缩略图生效，不会搬移旧缓存。`set-cache --default` 清除自定义值并恢复上述默认目录。`clear-thumbnails` 不递归，只删除缓存根目录中符合 SHA-256 文件名规则的普通 JPG 文件（包括损坏缓存），保留临时文件、子目录和其他用户文件；其他缓存目录内容不会被删除。每次诊断和缩略图响应都会扫描缓存目录以计算占用。

## 本地转写协议

用 `probe` 响应中的音轨 `index` 作为 `--stream-index`。命令行模型和解释器覆盖保存的设置，缺少解释器设置时尝试当前进程的 `python`。必须提供本地模型目录。默认语言为 `zh`，`--language auto` 委托模型判断，也可传引擎支持的语言码。

~~~powershell
$asrPython = (Resolve-Path '.\.venv-asr\Scripts\python.exe').Path
.\target\debug\smartcut-cli.exe set-asr-config --model-dir 'D:\模型\tiny' --python $asrPython --json
.\target\debug\smartcut-cli.exe transcribe --input 'D:\素材\采访.mp4' --stream-index 2 --language zh --json
~~~

首次识别时，CLI 可以先输出 `event: "progress"` 等 JSON 行。进度值为 0 至 1。worker 的 `complete` 在 Rust 内部消费，桌面只收到进度行及一条最终结果行。调用方应检查 CLI 退出码和最终 `ok` 后再读取证据文件。向 stdin 写一行 `cancel` 可请求取消。缓存命中时可直接返回最终结果。`--cache-only` 只检查缓存：命中仍返回完整结果；未命中返回 `{"ok":true,"cached":false,"cacheKey":"…"}`，不解码音频或启动 Python。

| 成功响应字段 | 含义 |
|---|---|
| `ok`、`cached`、`cacheKey` | 成功状态、是否复用及缓存键 |
| `transcriptPath` | UTF-8 JSON 文件的本地路径 |
| `segmentCount`、`durationMs` | 句段数和送入引擎的音频时长，毫秒 |
| `language`、`modelPath` | 引擎返回的语言及本次模型目录 |

结果文件带 `schemaVersion: 1` 和 `protocolVersion: 1`。顶层记录 `provider`、`providerVersion`、`modelPath`、`language`、`languageProbability`、`durationMs` 和 `segments`。每个片段含 `startMs`、`endMs`、`text` 和 `words`。每个词有同单位的起止时间、`text` 和 `probability`。概率可为 `null`，结果均使用源音轨时间。WPF 按片段导入人工选择的字幕。

`diagnostics` 的 `capabilities.ai` 列出引擎、设备、计算类型、模型目录和 Python 路径，`transcription` 表示已实现此功能。实际依赖和权重在执行识别时加载。

`diagnostics.storage.transcriptCacheDirectory` 指向当前数据库父目录下的 `cache/transcripts`，`transcriptCacheBytes` 单列该目录占用，`implementedEvidenceKinds` 含 `transcript`。旧字段 `cacheDirectory`、`cacheBytes`、`implementedKinds` 仍描述缩略图。变更缩略图目录或执行 `clear-thumbnails` 不影响转写缓存。

## 口播建议请求

`suggest-plan --request FILE --json` 读取最多 32 MiB 的 UTF-8 JSON。请求中的源时长和区间均用整数毫秒，单个区间为左闭右开 `{startMs,endMs}`。必须提供非空 `speech` 及 15 至 100 的整数 `targetPercent`；可选 `quiet` 和 `locked` 省略时等同于空数组。传入 `quiet` 即表示允许算法排除其中未受保护的低音量时间。各类区间最多 200,000 项。

~~~json
{"durationMs":10000,"targetPercent":15,
 "speech":[{"startMs":1000,"endMs":2000},{"startMs":3000,"endMs":4000},{"startMs":6000,"endMs":7000}],
 "quiet":[{"startMs":4000,"endMs":6000}],"locked":[{"startMs":6000,"endMs":7000}]}
~~~

成功响应中 `suggestion.keep` 为按源时间排序、合并相邻片段后的候选区间。摘要含 `sourceMs`、`effectiveMs`、`targetPercent`、`targetMs`、`actualMs`、`protectedMs` 和可向用户显示的 `reason`。上例目标分母为 8000 ms、目标为 1200 ms，但因首句、未知内容和人工保护已占 7000 ms，结果保留 7000 ms。命令只计算候选，桌面点击应用后才写入草稿。

## 剪辑计划 schema 1 至 4

CLI 接受剪辑计划 schema 1 至 4。v2 增加 `outputAudioStreamIndices` 交付音轨选择字段。省略该字段或设置为 `null` 与旧版行为兼容，表示保留所有音轨。空数组表示不输出音频。非空数组按列出的 ffprobe 全局流索引和顺序输出。索引必须唯一且指向音频流，否则导出时会报错。桌面界面默认选中全部交付音轨。

字幕可带源毫秒级的 `words` 数组，每项包含 `startMs`、`endMs`、`text`。普通 SRT、独立简繁 SRT/ASS 和 Premiere 双 SRT 共用同一时间轴。跨删除区的字幕只保留完整且可与原文对应的词，切断词、词证据失配时该句列为待复核。独立字幕包的 `remapped` 表示按词重新映射的源字幕数，`reviewCueIndices` 给出从 1 开始的待复核源字幕序号。

v4 可指定 `"continuousAudio": {"streamIndex": 2, "sourceStartMs": 1000}`。此轨从源时间 1 秒连续播放到成片末尾，其他轨按保留段剪切。起点必须位于素材内，所选流必须包含在交付音轨中。流的延迟和尾部空缺以静音补齐。省略字段时沿用同步硬切。后续分轨和混音直接使用已发布的 MP4，交付报告记录该成片的冻结修订和连续轨时钟。

可选 `locked` 与 `keep` 同为秒区间数组。省略时为空，非空锁定段必须由保留段完整覆盖。

v3 增加可空字段 `analysisAudioStreamIndex`。桌面默认将第一条音轨设为分析轨；用户可试听并另选一条，选择与交付音轨勾选独立保存。旧版计划缺少该字段时恢复为素材的第一条音轨；没有音轨时保持未选择。导出前 Rust 会检查已配置索引仍指向源素材中的音频流。桌面试听和转写均使用该字段选定的音轨，成片使用交付轨列表。

~~~json
{
  "schemaVersion": 3,
  "jobId": null,
  "sourcePath": "D:/media/片段.mp4",
  "durationSeconds": 12.0,
  "outputPath": "D:/exports/片段-cut.mp4",
  "srtPath": "D:/exports/片段-cut.srt",
  "keep": [
    { "startSeconds": 1.0, "endSeconds": 3.0 },
    { "startSeconds": 8.0, "endSeconds": 10.0 }
  ],
  "outputAudioStreamIndices": [1, 3],
  "analysisAudioStreamIndex": 1,
  "subtitles": [
    { "startSeconds": 1.4, "endSeconds": 2.6, "text": "示例字幕" }
  ]
}
~~~

上例会按 ffprobe 流索引 `1`、`3` 的顺序输出两条音轨。实际索引需从当前素材探测结果读取，不能假定音轨编号与全局流索引相同。

输入时间以秒表达，Rust 转成整数毫秒 tick 后校验。保留段为 [start,end)，必须有序、无重叠且位于素材范围内。SRT 的时间映射与每条保留段拼接后的输出时间保持一致。跨越删除点的字幕不会被擅自拆句，会留给用户复核。

## 输出

- 普通操作输出一行 JSON；失败时也输出 JSON 错误对象并使用非零退出码。
- 导出期间输出多行 JSON 进度事件，最终输出一个 ok: true 结果。
- 桌面端显示错误码和可操作提示，不把 stderr 或异常静默丢弃。
- 数据库位置默认为 %LOCALAPPDATA%/SmartCut-Rust/state.db。自动化和本地隔离验证可用 SMARTCUT_DATABASE 环境变量指定独立数据库。
- 任务由 Rust 持久化；界面可以在进程中断后读取最后保存的草稿重新导出。

CLI 协议升级规则：新增字段保持可选；改变字段意义或时间单位时提升 schema 主版本，并由桌面显式拒绝不兼容版本。

## AI 模型服务

使用 `model-service --action list --provider ID --endpoint URL --json` 获取 `models` 数组，`--action test --model MODEL` 用一条固定示例验证分级。可选服务 ID 为 `deepseek`、`glm`、`openai`、`responses`、`compatible`、`claude`、`gemini`、`ollama`、`lmstudio`。CLI 从本次进程的 `SMARTCUT_RANK_API_KEY` 读取可选凭据。生成候选仍用 `suggest-plan` 与原句数组，服务排序须带 `consent: true`。服务调用无需 Python。

使用 `inspect-asr-model --inspect-hub LINK --json` 读取文件信息。确认后将返回的固定 `url`、`bytes`、`sha256` 分别传给 `--prepare-hub`、`--bytes`、`--sha256`，并用 `--directory` 指定保存位置。成功返回校验通过的文件路径。[模型使用指南](AI模型接入.md)

## 声音区间

运行 `analyze-audio --input FILE --stream-index N [--threshold-db -45] [--minimum-ms 500] [--ffmpeg PATH] [--ffprobe PATH] --json`。参数 N 是全局音轨索引。返回 `analysis`，含 `streamIndex`、源时长 `durationMs`、`thresholdDb`、`minimumMs` 和 `intervals`；每个区间是左闭右开的源时间 `{startMs,endMs,kind}`，`kind` 为 `silence` 或 `activity`。可通过 stdin 发送一行 `cancel`。

## 任务握手与独立 Premiere CLI

服务名为 `smartcut-` 加 32 位十六进制随机请求编号。WPF 使用 CurrentUserOnly 创建管道后再启动 `smartcut-cli pipe --name NAME`。第一行 UTF-8 JSON 以换行结束，最大 256 KiB。`params` 是字符串键值对象，`method` 与命令名相同。

~~~json
{"schema":1,"requestId":"0123456789abcdef0123456789abcdef","method":"list-jobs","params":{}}
~~~

Rust 在同一管道返回带 schema、requestId 和应用 version 的一行 JSON，随后执行操作并在 stdout 发出最终结果。版本或编号不匹配即中止。可用 `scripts/verify-pipe.ps1` 检查实际握手。

独立宿主工具 `smartcut-premiere prepare SNAPSHOT PLAN PROBE NEW_DIR [TRADITIONAL_SRT]` 生成映射与交付目录。`verify-original DIR` 校验原工程及备份，`import-legacy OLD_PLAN PROBE NEW_PLAN` 校验旧素材身份并迁移保留区间。宿主矩阵和用例见[Premiere 指南](Premiere.md)。
