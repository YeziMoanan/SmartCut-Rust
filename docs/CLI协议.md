# 桌面与 Rust CLI 协议

桌面端不直接写任务数据库。它将一个 JSON 文件交给 smartcut-cli，Rust CLI 校验剪辑计划并负责所有 SQLite 写入。进程参数由 ProcessStartInfo.ArgumentList 按参数逐项传递，不经 shell 拼接。

## 命令

| 命令 | 用途 |
| --- | --- |
| diagnostics --json [--ffmpeg PATH] [--ffprobe PATH] | 返回 ffmpeg/ffprobe 的可用状态、路径和版本，并检查 H.264/libx264 与 AAC 输出编码器；路径可以是工具文件或工具目录 |
| probe --input FILE --json [--ffprobe PATH] | 探测视频及所有音轨 |
| thumbnail --input FILE --time-ms N [--width PX] [--height PX] --json [--ffmpeg PATH] | 从视频抽取封面帧并写入或复用本地缩略图缓存 |
| audio-preview --input FILE --stream-index N --start-ms N [--duration-ms N] --json [--ffmpeg PATH] [--ffprobe PATH] | 按 ffprobe 全局流索引提取短试听；时长限 1–5000 毫秒，输出 48 kHz、双声道、16 位 PCM WAV 到系统临时目录。取消通过 stdin 的 `cancel` 命令发送 |
| set-cache --directory PATH --json；set-cache --default --json | 保存自定义缩略图目录，或恢复默认目录。自定义目录必须已存在 |
| clear-thumbnails --json | 只清理当前缓存目录顶层文件名符合 64 位十六进制缓存键的 JPG 文件，并返回删除数与释放字节数 |
| save-plan --plan FILE --json | 验证并保存任务草稿 |
| list-jobs --json | 返回最近任务 |
| load-plan --id JOB_ID --json | 返回可恢复的剪辑计划 |
| set-tools --ffmpeg PATH --ffprobe PATH --json | 由 Rust 将工具路径保存到 SQLite |
| export --plan FILE --json [--ffmpeg PATH] [--ffprobe PATH] | 先按计划检查输出所需编码器，再生成 MP4/SRT、复核并登记产物；始终要求 H.264/libx264，仅当交付音轨非空时要求 AAC |

`audio-preview` 的成功响应包含 `preview.path`（由 CLI 在系统临时目录创建）、`streamIndex`、`startMs` 和实际 `durationMs`。WPF 播放完成或停止后删除该文件；调用方也可通过 stdin 写入 `cancel` 请求取消 FFmpeg。CLI 在解码前用 ffprobe 校验流索引及音轨类型，不接受目录外输出路径。

FFmpeg/ffprobe 路径命令行参数优先级高于 SQLite 设置，再回退到当前进程的 PATH。SmartCut 不修改系统 PATH。`diagnostics` 的 `storage` 包含 `stateDirectory`、`databasePath`、`cacheDirectory`、`cacheBytes`、`cacheImplemented`、`implementedKinds`、`cacheError` 和 `error`。当前 `cacheImplemented` 为 `true`，但 `implementedKinds` 仅含 `thumbnail`；缓存目录默认为 `%LOCALAPPDATA%/SmartCut-Rust/cache/thumbnails`，没有 `LOCALAPPDATA` 时使用当前工作目录下 `local-data/cache/thumbnails`。`cacheBytes` 只统计命名为 64 位十六进制 SHA-256 且 JPEG 首尾标记有效的缓存文件，不计临时文件。缓存目录尚未创建时返回 0 和 `cache_directory_missing`，这是空缓存状态；其他读取错误会通过 `{code,message}` 返回。`thumbnail` 成功响应还会在顶层返回 `cacheDirectory`、`cacheBytes` 和 `cacheError`，以及 `thumbnail.path`、`cacheHit` 和 `sizeBytes`。缓存键基于素材规范路径、文件大小、修改时间、抽帧毫秒、输出尺寸和 FFmpeg 版本；不会对源视频全文计算哈希。素材绝对路径由桌面在导入后显示，不属于 diagnostics 响应。应用读取源素材，不复制或搬移素材文件，也不搬移数据库。`diagnostics` 的 `capabilities.outputEncoders` 返回 `checked`、`error`、`h264Libx264`、`aac` 和 `ready`。`checked` 表示能否读取所选 FFmpeg 的编码器清单，检查失败时 `error` 给出原因，不能据此断言编码器缺失；`ready` 仅在检查成功且 `libx264`、AAC 都齐备时为 true。`export` 根据计划选择的交付音轨，在创建临时产物和启动渲染前检查编码器：始终要求 `libx264`，仅在输出音轨非空时要求 AAC；缺项时返回错误。

`set-cache --directory PATH` 将规范化后的已存在目录保存到 SQLite；该设置只对缩略图生效，不会搬移旧缓存。`set-cache --default` 清除自定义值并恢复上述默认目录。`clear-thumbnails` 不递归，只删除缓存根目录中符合 SHA-256 文件名规则的普通 JPG 文件（包括损坏缓存），保留临时文件、子目录和其他用户文件；其他缓存目录内容不会被删除。每次诊断和缩略图响应都会扫描缓存目录以计算占用。

## 剪辑计划 schema 3

CLI 接受剪辑计划 schema 1、2 和 3。v2 增加 `outputAudioStreamIndices` 交付音轨选择字段。省略该字段或设置为 `null` 与旧版行为兼容，表示保留所有音轨；空数组表示不输出音频；非空数组按列出的 ffprobe 全局流索引和顺序输出。索引必须唯一且指向音频流，否则导出时会报错。桌面界面默认选中全部交付音轨。

v3 增加可空字段 `analysisAudioStreamIndex`。桌面默认将第一条音轨设为分析轨；用户可试听并另选一条，选择与交付音轨勾选独立保存。旧版计划缺少该字段时恢复为素材的第一条音轨；没有音轨时保持未选择。导出前 Rust 会检查已配置索引仍指向源素材中的音频流。该字段目前用于选择与试听，ASR 和内容分析尚未实现。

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
