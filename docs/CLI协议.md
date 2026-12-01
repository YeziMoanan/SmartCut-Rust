# 桌面与 Rust CLI 协议 v1

桌面端不直接写任务数据库。它将一个 JSON 文件交给 smartcut-cli，Rust CLI 校验剪辑计划并负责所有 SQLite 写入。进程参数由 ProcessStartInfo.ArgumentList 按参数逐项传递，不经 shell 拼接。

## 命令

| 命令 | 用途 |
| --- | --- |
| diagnostics --json [--ffmpeg PATH] [--ffprobe PATH] | 返回外部媒体工具能力；路径可以是工具文件或工具目录 |
| probe --input FILE --json [--ffprobe PATH] | 探测视频及所有音轨 |
| save-plan --plan FILE --json | 验证并保存任务草稿 |
| list-jobs --json | 返回最近任务 |
| load-plan --id JOB_ID --json | 返回可恢复的剪辑计划 |
| set-tools --ffmpeg PATH --ffprobe PATH --json | 由 Rust 将工具路径保存到 SQLite |
| export --plan FILE --json [--ffmpeg PATH] [--ffprobe PATH] | 按剪辑计划生成 MP4/SRT、复核并登记产物 |

FFmpeg/ffprobe 路径命令行参数优先级高于 SQLite 设置，再回退到当前进程的 PATH。SmartCut 不修改系统 PATH。

## 剪辑计划 v1

~~~json
{
  "schemaVersion": 1,
  "jobId": null,
  "sourcePath": "D:/media/片段.mp4",
  "durationSeconds": 12.0,
  "outputPath": "D:/exports/片段-cut.mp4",
  "srtPath": "D:/exports/片段-cut.srt",
  "keep": [
    { "startSeconds": 1.0, "endSeconds": 3.0 },
    { "startSeconds": 8.0, "endSeconds": 10.0 }
  ],
  "subtitles": [
    { "startSeconds": 1.4, "endSeconds": 2.6, "text": "示例字幕" }
  ]
}
~~~

输入时间以秒表达，Rust 转成整数毫秒 tick 后校验。保留段为 [start,end)，必须有序、无重叠且位于素材范围内。SRT 的时间映射与每条保留段拼接后的输出时间保持一致。跨越删除点的字幕不会被擅自拆句，会留给用户复核。

## 输出

- 普通操作输出一行 JSON；失败时也输出 JSON 错误对象并使用非零退出码。
- 导出期间输出多行 JSON 进度事件，最终输出一个 ok: true 结果。
- 桌面端显示错误码和可操作提示，不把 stderr 或异常静默丢弃。
- 数据库位置默认为 %LOCALAPPDATA%/SmartCut-Rust/state.db。自动化和本地隔离验证可用 SMARTCUT_DATABASE 环境变量指定独立数据库。
- 任务由 Rust 持久化；界面可以在进程中断后读取最后保存的草稿重新导出。

CLI 协议升级规则：新增字段保持可选；改变字段意义或时间单位时提升 schema 主版本，并由桌面显式拒绝不兼容版本。
