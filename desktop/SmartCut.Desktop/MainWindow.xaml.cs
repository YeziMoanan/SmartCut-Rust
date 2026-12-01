using System.Collections.ObjectModel;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using Microsoft.Win32;
using SmartCut.Desktop.Models;
using SmartCut.Desktop.Services;

namespace SmartCut.Desktop;

public partial class MainWindow : Window
{
    private static readonly HashSet<string> SupportedVideoExtensions = new(StringComparer.OrdinalIgnoreCase)
    {
        ".mp4", ".mkv", ".mov", ".avi", ".webm", ".m4v", ".ts", ".mts",
    };

    private static readonly JsonSerializerOptions JsonOptions = new(JsonSerializerDefaults.Web)
    {
        WriteIndented = true,
        PropertyNameCaseInsensitive = true,
    };

    public EditableRows<KeepSegment> Keeps { get; } = [];
    public EditableRows<SubtitleDraft> Subtitles { get; } = [];
    public ObservableCollection<AudioTrackDraft> AudioTracks { get; } = [];

    private readonly DispatcherTimer _previewTimer = new() { Interval = TimeSpan.FromMilliseconds(200) };
    private readonly SemaphoreSlim _draftSaveLock = new(1, 1);
    private CancellationTokenSource? _exportCancellation;
    private CancellationTokenSource? _thumbnailCancellation;
    private CancellationTokenSource? _analysisPreviewCancellation;
    private Task? _thumbnailTask;
    private Task? _analysisPreviewTask;
    private Task? _activeCacheTask;
    private Task? _activeExportTask;
    private string? _sourcePath;
    private string? _analysisPreviewPath;
    private AudioTrackDraft? _analysisPreviewTrack;
    private MediaPlayer? _analysisPreviewPlayer;
    private int _analysisPreviewGeneration;
    private string? _jobId;
    private ulong _planRevision;
    private readonly string _sessionFile = Guid.NewGuid().ToString("N");
    private string? _stateDirectory;
    private string? _databasePath;
    private string? _storageError;
    private string? _cacheDirectory;
    private string? _cacheError;
    private string? _cacheErrorCode;
    private double? _cacheBytes;
    private bool? _cacheImplemented;
    private double _durationSeconds;
    private bool _mediaOpened;
    private bool _mediaFailed;
    private bool _isClosing;
    private bool _closePending;
    private bool _allowClose;
    private bool _suppressAudioSelectionEvents;
    private bool _isImporting;

    public MainWindow()
    {
        InitializeComponent();
        DataContext = this;
        InitializeSuggestions();
        InitializeQueue();
        UpdateTranscriptionControls();
        _previewTimer.Tick += (_, _) => UpdatePreviewTime();
    }

    private async void Window_Loaded(object sender, RoutedEventArgs e)
    {
        await RefreshDiagnosticsAsync(restoreConfiguredPaths: true);
        await RefreshJobsAsync();
    }

    private async void Window_Closing(object? sender, System.ComponentModel.CancelEventArgs e)
    {
        if (_savingCandidate) {
            e.Cancel = true;
            SetStatus("正在保存候选及审片记录，请稍后关闭。");
            return;
        }
        if (_isImporting || (_restoringPlan && _activeTranscriptionTask is not { IsCompleted: false }))
        {
            e.Cancel = true;
            SetStatus("正在读取素材或草稿，请稍后再关闭窗口。");
            return;
        }

        if (QueueSheet.IsWorking)
        {
            e.Cancel = true;
            SetStatus("队列仍在处理，请在导出队列中查看或取消剩余任务。");
            QueueSheet.Visibility = Visibility.Visible;
            return;
        }

        if (_allowClose)
        {
            _isClosing = true;
            await StopTranscriptionAsync();
            await StopPreviewAsync();
            return;
        }

        if (_closePending)
        {
            e.Cancel = true;
            return;
        }

        if (_calculatingCandidate is not null || _preferenceSession is not null)
        {
            e.Cancel = true;
            _closePending = true;
            await StopCandidateAsync();
            _closePending = false;
            Close();
            return;
        }

        if (_activeCacheTask is { IsCompleted: false } activeCacheTask)
        {
            e.Cancel = true;
            _closePending = true;
            try
            {
                await activeCacheTask;
            }
            catch (Exception ex)
            {
                BottomStatusText.Text = $"缓存操作结束时遇到错误：{ex.Message}";
            }
            finally
            {
                _closePending = false;
                Close();
            }
            return;
        }

        if (_modelInspectionTask is { IsCompleted: false } modelInspection)
        {
            e.Cancel = true;
            _closePending = true;
            _modelInspection?.Cancel();
            await modelInspection;
            _closePending = false;
            Close();
            return;
        }

        if (_soundTask is { IsCompleted: false })
        {
            e.Cancel = true;
            _closePending = true;
            await StopSoundAnalysisAsync();
            _closePending = false;
            Close();
            return;
        }

        if (_activeTranscriptionTask is { IsCompleted: false } activeTranscription)
        {
            e.Cancel = true;
            _closePending = true;
            CancelTranscriptionButton.IsEnabled = false;
            TranscriptionStatusText.Text = "正在取消转写并清理临时音频…";
            _transcriptionCancellation?.Cancel();
            try
            {
                await activeTranscription;
            }
            catch (Exception ex)
            {
                TranscriptionStatusText.Text = $"转写停止时遇到错误：{ex.Message}";
            }
            finally
            {
                _closePending = false;
                if (!_allowClose) Close();
            }
            return;
        }

        if (_activeExportTask is { IsCompleted: false } activeExport)
        {
            e.Cancel = true;
            _closePending = true;
            _isClosing = true;
            ExportStatusText.Text = "正在取消导出并等待 Rust 核心退出…";
            _exportCancellation?.Cancel();
            await StopPreviewAsync();
            try
            {
                await activeExport;
            }
            catch (Exception ex)
            {
                ExportStatusText.Text = $"导出停止时遇到错误：{ex.Message}";
            }
            finally
            {
                await WaitForThumbnailAsync();
                _allowClose = true;
                Close();
            }
            return;
        }

        if (!string.IsNullOrWhiteSpace(_sourcePath))
        {
            e.Cancel = true;
            _closePending = true;
            SetExportEditingEnabled(false);
            CommitGridEdits();
            BottomStatusText.Text = "正在保存剪辑草稿…";
            var draftSaved = await SaveDraftQuietlyAsync();
            if (!draftSaved)
            {
                _closePending = false;
                SetExportEditingEnabled(true);
                var choice = MessageBox.Show(
                    this,
                    "最近的剪辑修改未能保存到任务库。仍要关闭窗口吗？",
                    "草稿未保存",
                    MessageBoxButton.YesNo,
                    MessageBoxImage.Warning);
                if (choice != MessageBoxResult.Yes)
                {
                    BottomStatusText.Text = "草稿未保存；请检查数据库后重试。";
                    return;
                }
            }
            _isClosing = true;
            await StopPreviewAsync();
            await WaitForThumbnailAsync();
            _allowClose = true;
            Close();
            return;
        }

        _isClosing = true;
        await StopPreviewAsync();
    }

    private async Task StopPreviewAsync()
    {
        _thumbnailCancellation?.Cancel();
        _previewTimer.Stop();
        try { PreviewElement.Stop(); } catch (InvalidOperationException) { }
        await StopAudioPreviewAsync();
    }

    private async Task WaitForThumbnailAsync()
    {
        _thumbnailCancellation?.Cancel();
        if (_thumbnailTask is { IsCompleted: false }) await _thumbnailTask;
    }

    private void MediaDropTarget_DragOver(object sender, DragEventArgs e)
    {
        var paths = ReadDroppedPaths(e.Data);
        if (paths is null || paths.Length == 0)
        {
            DropHintOverlay.Visibility = Visibility.Collapsed;
            e.Effects = DragDropEffects.None;
        }
        else
        {
            DropHintOverlay.Visibility = Visibility.Visible;
            if (paths.Length == 1 && IsSupportedVideoPath(paths[0]))
            {
                DropHintTitle.Text = "松开以载入视频";
                DropHintDetail.Text = "一次拖入一个视频文件";
                e.Effects = DragDropEffects.Copy;
            }
            else
            {
                DropHintTitle.Text = paths.Length == 1 ? "此文件暂不支持" : "一次只能导入一个文件";
                var rejection = paths.Length == 1
                    ? "只接受单个视频文件，不支持文件夹或此格式"
                    : "请逐个拖入视频文件";
                DropHintDetail.Text = rejection;
                if (BottomStatusText.Text != rejection)
                    SetStatus(rejection);
                e.Effects = DragDropEffects.None;
            }
        }

        e.Handled = true;
    }

    private void MediaDropTarget_DragLeave(object sender, DragEventArgs e)
    {
        DropHintOverlay.Visibility = Visibility.Collapsed;
        e.Handled = true;
    }

    private async void MediaDropTarget_Drop(object sender, DragEventArgs e)
    {
        DropHintOverlay.Visibility = Visibility.Collapsed;
        e.Handled = true;

        var paths = ReadDroppedPaths(e.Data);
        if (paths is null || paths.Length == 0)
        {
            SetStatus("请将一个本地视频文件拖到预览区。");
            return;
        }
        if (paths.Length != 1)
        {
            SetStatus("一次只能导入一个视频，请逐个拖入。");
            return;
        }

        var path = paths[0];
        if (Directory.Exists(path))
        {
            SetStatus("预览区只接受视频文件，不支持文件夹。");
            return;
        }
        if (!IsSupportedVideoPath(path))
        {
            SetStatus("该格式暂不支持；可导入 MP4、MKV、MOV、AVI、WebM、M4V、TS 或 MTS。");
            return;
        }
        if (!File.Exists(path))
        {
            SetStatus("找不到拖入的视频文件，请确认文件仍在原位置。");
            return;
        }

        await ImportMediaAsync(path);
    }

    private static string[]? ReadDroppedPaths(IDataObject data)
    {
        if (!data.GetDataPresent(DataFormats.FileDrop)) return null;
        return data.GetData(DataFormats.FileDrop) as string[];
    }

    private static bool IsSupportedVideoPath(string path) => SupportedVideoExtensions.Contains(Path.GetExtension(path));

    private async void Import_Click(object sender, RoutedEventArgs e)
    {
        var dialog = new OpenFileDialog
        {
            Title = "选择要剪辑的视频",
            Filter = "视频文件|*.mp4;*.mkv;*.mov;*.avi;*.webm;*.m4v;*.ts;*.mts|所有文件|*.*",
            CheckFileExists = true,
            Multiselect = false,
        };
        if (dialog.ShowDialog(this) == true)
            await ImportMediaAsync(dialog.FileName);
    }

    private async Task<bool> ImportMediaAsync(string path, bool forRestore = false)
    {
        if (_restoringPlan && !forRestore)
        {
            SetStatus("正在恢复草稿，恢复完成后可更换素材。");
            return false;
        }
        if (_isImporting)
        {
            SetStatus("正在读取另一份素材，请稍后再导入。");
            return false;
        }
        if (_activeExportTask is { IsCompleted: false })
        {
            SetStatus("导出期间不能替换素材，请等待导出结束。");
            return false;
        }
        if (_activeCacheTask is { IsCompleted: false })
        {
            SetStatus("缓存目录操作期间不能替换素材，请稍后再试。");
            return false;
        }
        if (!File.Exists(path))
        {
            ShowError("找不到素材", $"文件不存在：\n{path}");
            return false;
        }

        _isImporting = true;
        SetExportEditingEnabled(false);
        ExportButton.IsEnabled = false;
        SetStatus("正在读取媒体流…");
        try
        {
            await StopSoundAnalysisAsync();
            await StopTranscriptionAsync();
            await StopAudioPreviewAsync();
            var args = WithToolPaths(["probe", "--input", path, "--json"]);
            var result = await RunCliAsync(args, CancellationToken.None);
            using var document = ParseLastJson(result);
            if (result.ExitCode != 0 || document is null || !ReadOk(document.RootElement))
            {
                ShowCliFailure("无法读取这段视频", result, document);
                return false;
            }

            var root = document.RootElement;
            var media = FindObject(root, "media") ?? root;
            var sourcePath = Path.GetFullPath(path);
            var durationSeconds = FindDouble(media, "durationSeconds", "duration_seconds", "duration")
                                  ?? FindDouble(root, "durationSeconds", "duration_seconds", "duration")
                                  ?? 0;
            if (!double.IsFinite(durationSeconds) || durationSeconds <= 0)
            {
                ShowError("媒体信息不完整", "探测结果没有有效的视频时长，请检查素材后重试。");
                return false;
            }
            var previewUri = new Uri(sourcePath, UriKind.Absolute);
            var mediaInfo = BuildMediaInfo(media, durationSeconds);
            var audioTracks = ReadAudioTracks(media);
            var outputDirectory = Path.GetDirectoryName(sourcePath) ?? Environment.GetFolderPath(Environment.SpecialFolder.MyVideos);
            var outputStem = Path.GetFileNameWithoutExtension(sourcePath) + "_剪辑";

            _thumbnailCancellation?.Cancel();
            if (_thumbnailTask is { IsCompleted: false }) await _thumbnailTask;
            _thumbnailCancellation?.Dispose();
            _thumbnailCancellation = new CancellationTokenSource();
            _sourcePath = sourcePath;
            _durationSeconds = durationSeconds;
            _jobId = null;
            _appliedEvidence = _undoEvidence = null;
            _planRevision = 0;
            RestoreManualLocks([]);
            HeaderProjectName.Text = Path.GetFileName(path);
            SidebarMediaName.Text = Path.GetFileName(path);
            SidebarMediaMeta.Text = FormatDuration(_durationSeconds);
            MediaNameText.Text = Path.GetFileName(path);
            MediaInfoText.Text = mediaInfo;
            MediaPathText.Text = $"素材位置：{sourcePath}";
            ReplaceAudioTracks(audioTracks);

            Keeps.Clear();
            if (_durationSeconds > 0)
                Keeps.Add(new KeepSegment { Number = 1, StartSeconds = 0, EndSeconds = _durationSeconds });
            Subtitles.Clear();
            ClearSoundEvidence();
            ClearTranscript("可选择分析轨并开始转写。");
            RefreshKeepSummary();

            OutputPathBox.Text = Path.Combine(outputDirectory, outputStem + ".mp4");

            PreviewElement.Stop();
            _mediaOpened = false;
            _mediaFailed = false;
            PreviewPoster.Source = null;
            PreviewPosterStatusText.Text = "正在生成预览封面…";
            PreviewPosterOverlay.Visibility = Visibility.Visible;
            PreviewElement.Source = previewUri;
            PreviewEmptyState.Visibility = Visibility.Collapsed;
            _thumbnailTask = LoadThumbnailAsync(sourcePath, durationSeconds, _thumbnailCancellation.Token);
            SeekSlider.Maximum = Math.Max(1, _durationSeconds);
            SeekSlider.Value = 0;
            UpdatePreviewTime();
            SetStatus($"已载入 {Path.GetFileName(path)}，{FormatDuration(_durationSeconds)}");
            return true;
        }
        catch (Exception ex)
        {
            SetStatus("读取素材失败");
            ShowError("导入失败", ex.Message);
            return false;
        }
        finally
        {
            _isImporting = false;
            var editingEnabled = !_isClosing && !_closePending && !_restoringPlan && _activeExportTask is not { IsCompleted: false };
            SetExportEditingEnabled(editingEnabled);
            ExportButton.IsEnabled = editingEnabled;
        }
    }

    private async Task LoadThumbnailAsync(string sourcePath, double durationSeconds, CancellationToken cancellationToken)
    {
        try
        {
            var timeMilliseconds = (long)Math.Round(Math.Min(durationSeconds * 500, long.MaxValue), MidpointRounding.AwayFromZero);
            var result = await RunCliAsync(
                WithToolPaths(["thumbnail", "--input", sourcePath, "--time-ms", timeMilliseconds.ToString(System.Globalization.CultureInfo.InvariantCulture), "--json"]),
                cancellationToken);
            cancellationToken.ThrowIfCancellationRequested();
            using var document = ParseLastJson(result);
            if (result.ExitCode != 0 || document is null || !ReadOk(document.RootElement))
            {
                if (string.Equals(_sourcePath, sourcePath, StringComparison.OrdinalIgnoreCase))
                {
                    var failedDocument = document?.RootElement;
                    var error = failedDocument is { } rootElement ? FindObject(rootElement, "error") : null;
                    var message = error is { } errorObject ? FindString(errorObject, "message") : null;
                    PreviewPosterStatusText.Text = string.IsNullOrWhiteSpace(message)
                        ? "封面帧不可用；仍可手动设置剪辑区间"
                        : $"封面帧不可用：{LimitText(message, 100)}";
                    if (failedDocument is { } failedRoot) UpdateStorageDetail(failedRoot);
                }
                return;
            }

            var root = document.RootElement;
            var thumbnail = FindObject(root, "thumbnail");
            var thumbnailPath = thumbnail is { } thumbnailObject ? FindString(thumbnailObject, "path") : null;
            if (string.IsNullOrWhiteSpace(thumbnailPath) || !File.Exists(thumbnailPath))
                throw new InvalidDataException("Rust 核心没有返回可读取的缩略图文件。");

            var image = new BitmapImage();
            image.BeginInit();
            image.CacheOption = BitmapCacheOption.OnLoad;
            image.CreateOptions = BitmapCreateOptions.IgnoreImageCache;
            using (var stream = File.OpenRead(thumbnailPath))
            {
                image.StreamSource = stream;
                image.EndInit();
                image.Freeze();
            }

            if (!string.Equals(_sourcePath, sourcePath, StringComparison.OrdinalIgnoreCase)) return;
            PreviewPoster.Source = image;
            if (!_mediaOpened)
            {
                PreviewPosterOverlay.Visibility = Visibility.Visible;
                PreviewPosterStatusText.Text = _mediaFailed
                    ? "系统预览解码器不可用，已显示封面帧"
                    : "正在打开视频预览…";
            }

            if (FindDouble(root, "cacheBytes") is { } cacheBytes)
                UpdateStorageDetail(root, cacheBytes);
        }
        catch (OperationCanceledException)
        {
            // A newer import or window close owns the preview now.
        }
        catch (Exception ex)
        {
            if (string.Equals(_sourcePath, sourcePath, StringComparison.OrdinalIgnoreCase))
                PreviewPosterStatusText.Text = $"封面帧不可用：{LimitText(ex.Message, 100)}";
        }
    }

    private void UpdateStorageDetail(JsonElement root, double? cacheBytesOverride = null)
    {
        var storage = FindObject(root, "storage");
        if (storage is { } value)
        {
            _stateDirectory = FindString(value, "stateDirectory");
            _databasePath = FindString(value, "databasePath");
            _storageError = FindString(value, "error");
            UpdateCacheFields(value);
        }
        UpdateCacheFields(root);
        if (cacheBytesOverride is not null) _cacheBytes = cacheBytesOverride;
        RenderStorageDetail();
    }

    private void UpdateCacheFields(JsonElement value)
    {
        if (FindString(value, "cacheDirectory") is { } cacheDirectory) _cacheDirectory = cacheDirectory;
        if (FindDouble(value, "cacheBytes") is { } cacheBytes) _cacheBytes = cacheBytes;
        if (FindBoolean(value, "cacheImplemented") is { } cacheImplemented) _cacheImplemented = cacheImplemented;
        if (TryGetProperty(value, "cacheError", out var cacheErrorValue))
        {
            if (cacheErrorValue.ValueKind == JsonValueKind.Object)
            {
                _cacheErrorCode = FindString(cacheErrorValue, "code");
                _cacheError = FindString(cacheErrorValue, "message") ?? "未知缓存错误";
            }
            else if (cacheErrorValue.ValueKind == JsonValueKind.String)
            {
                _cacheErrorCode = null;
                _cacheError = cacheErrorValue.GetString();
            }
            else if (cacheErrorValue.ValueKind == JsonValueKind.Null)
            {
                _cacheErrorCode = null;
                _cacheError = null;
            }
            else
            {
                _cacheErrorCode = null;
                _cacheError = "缓存诊断返回了无法识别的错误格式";
            }
        }
    }

    private void RenderStorageDetail()
    {
        var cacheLine = _cacheErrorCode == "cache_directory_missing"
            ? "缩略图缓存：0 B · 尚未生成"
            : _cacheError is not null
                ? $"缩略图缓存统计不可用：{_cacheError}"
                : _cacheImplemented == true
                    ? $"缩略图缓存：{FormatByteCount(_cacheBytes ?? 0)}"
                    : "缓存尚未实现";
        var storageLine = _storageError is null
            ? $"状态目录：{_stateDirectory ?? "未知"}\nSQLite：{_databasePath ?? "未知"}"
            : $"无法读取应用数据位置：{_storageError}";
        StorageDetailText.Text = $"{storageLine}\n缓存目录：{_cacheDirectory ?? "未知"}\n{cacheLine}";
    }

    private static string FormatByteCount(double bytes)
    {
        if (!double.IsFinite(bytes) || bytes < 0) return "未知";
        string[] units = ["B", "KB", "MB", "GB", "TB"];
        var unit = 0;
        while (bytes >= 1024 && unit < units.Length - 1)
        {
            bytes /= 1024;
            unit++;
        }
        return unit == 0 ? $"{bytes:F0} {units[unit]}" : $"{bytes:F1} {units[unit]}";
    }

    private static string LimitText(string value, int maxLength) =>
        value.Length <= maxLength ? value : value[..maxLength] + "…";

    private void ReplaceAudioTracks(IEnumerable<AudioTrackDraft> tracks)
    {
        foreach (var track in AudioTracks)
            track.PropertyChanged -= AudioTrack_PropertyChanged;

        _suppressAudioSelectionEvents = true;
        try
        {
            AudioTracks.Clear();
            foreach (var track in tracks)
            {
                track.PropertyChanged += AudioTrack_PropertyChanged;
                AudioTracks.Add(track);
            }
        }
        finally
        {
            _suppressAudioSelectionEvents = false;
        }

        AudioTracksEmptyText.Visibility = AudioTracks.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        SetContinuousChoices();
        ResetAuxiliaryChoices();
        UpdateAudioTrackSelectionSummary();
    }

    private async void AudioTrack_PropertyChanged(object? sender, PropertyChangedEventArgs e)
    {
        if (_suppressAudioSelectionEvents) return;
        if (e.PropertyName == nameof(AudioTrackDraft.IsSelected))
            UpdateAudioTrackSelectionSummary();

        if (e.PropertyName == nameof(AudioTrackDraft.IsAnalysisSelected)
            && sender is AudioTrackDraft { IsAnalysisSelected: true } selectedTrack)
        {
            ClearSoundEvidence();
            ClearTranscript("已更换分析轨，可重新转写。");
            _suppressAudioSelectionEvents = true;
            try
            {
                foreach (var track in AudioTracks)
                    track.IsAnalysisSelected = ReferenceEquals(track, selectedTrack);
            }
            finally
            {
                _suppressAudioSelectionEvents = false;
            }
            ResetAuxiliaryChoices();
            UpdateCandidateControls();
            await StopTranscriptionAsync();
            await StopAudioPreviewAsync();
        }
        else if (e.PropertyName == nameof(AudioTrackDraft.IsAnalysisSelected))
        {
            return;
        }

        if (_suppressAudioSelectionEvents || string.IsNullOrWhiteSpace(_sourcePath)) return;
        if (e.PropertyName is nameof(AudioTrackDraft.IsSelected) or nameof(AudioTrackDraft.IsAnalysisSelected))
            await SaveDraftQuietlyAsync();
    }

    private async void PreviewAudioTrack_Click(object sender, RoutedEventArgs e)
    {
        if (sender is not FrameworkElement { DataContext: AudioTrackDraft track }) return;
        if (ReferenceEquals(_analysisPreviewTrack, track) && track.IsPreviewing)
        {
            await StopAudioPreviewAsync();
            SetStatus("音轨试听已停止");
            return;
        }
        await PreviewAudioTrackAsync(track, (long)Math.Round(SeekSlider.Value * 1000), 5000);
    }

    private async Task PreviewAudioTrackAsync(AudioTrackDraft track, long requestedStartMs, long durationMs)
    {
        var sourcePath = _sourcePath;
        if (string.IsNullOrWhiteSpace(sourcePath) || _durationSeconds <= 0 || _isImporting || _isClosing)
            return;
        if (_activeExportTask is { IsCompleted: false })
        {
            SetStatus("导出期间无法试听音轨");
            return;
        }

        var stopGeneration = _analysisPreviewGeneration + 1;
        await StopAudioPreviewAsync();
        if (stopGeneration != _analysisPreviewGeneration || _sourcePath != sourcePath || _isClosing || _closePending
            || _isImporting || _restoringPlan || _activeExportTask is { IsCompleted: false } || !AudioTracks.Contains(track)) return;
        var generation = ++_analysisPreviewGeneration;
        var cancellation = new CancellationTokenSource();
        _analysisPreviewCancellation = cancellation;
        _analysisPreviewTrack = track;
        track.IsPreviewing = true;

        var startMs = Math.Max(0L, requestedStartMs);
        var maximumStart = Math.Max(0L, (long)Math.Floor(_durationSeconds * 1_000) - 1);
        startMs = Math.Min(startMs, maximumStart);
        if (_mediaOpened)
        {
            try { PreviewElement.Pause(); } catch (InvalidOperationException) { }
            PlayButton.Content = "▶";
            _previewTimer.Stop();
        }
        SetStatus($"正在准备 A{track.Number} 音轨试听…");

        try
        {
            var arguments = WithToolPaths([
                "audio-preview", "--input", sourcePath,
                "--stream-index", track.StreamIndex.ToString(System.Globalization.CultureInfo.InvariantCulture),
                "--start-ms", startMs.ToString(System.Globalization.CultureInfo.InvariantCulture),
                "--duration-ms", Math.Clamp(durationMs, 1L, 5000L).ToString(System.Globalization.CultureInfo.InvariantCulture), "--json",
            ]);
            var request = RunCliAsync(arguments, cancellation.Token);
            _analysisPreviewTask = request;
            var result = await request;
            if (!IsCurrentAudioPreview(generation, track))
            {
                using var staleDocument = ParseLastJson(result);
                if (staleDocument is not null)
                {
                    var removed = await DeleteManagedAudioPreviewAsync(ReadAudioPreviewPath(staleDocument.RootElement));
                    if (!removed && !_isClosing) SetStatus("试听文件仍被占用，超过 24 小时后会在下次试听时清理");
                }
                return;
            }

            using var document = ParseLastJson(result);
            if (result.ExitCode != 0 || document is null || !ReadOk(document.RootElement))
            {
                var error = FindObject(document?.RootElement ?? default, "error");
                var message = error is { } errorObject ? FindString(errorObject, "message") : null;
                SetStatus($"A{track.Number} 试听失败：{message ?? "检查 FFmpeg/ffprobe 配置后重试"}");
                await StopAudioPreviewAsync();
                return;
            }

            var previewPath = ReadAudioPreviewPath(document.RootElement);
            if (!IsManagedAudioPreviewPath(previewPath) || !File.Exists(previewPath))
                throw new InvalidDataException("Rust CLI 没有返回应用临时目录中的试听文件。");
            _analysisPreviewPath = previewPath;

            var player = new MediaPlayer();
            _analysisPreviewPlayer = player;
            player.MediaOpened += (_, _) =>
            {
                if (!IsCurrentAudioPreview(generation, track) || !ReferenceEquals(_analysisPreviewPlayer, player)) return;
                player.Play();
                SetStatus($"正在试听 A{track.Number} · 从 {FormatClock(startMs / 1_000d)} 开始");
            };
            player.MediaEnded += (_, _) => Dispatcher.BeginInvoke(async () =>
            {
                if (!IsCurrentAudioPreview(generation, track) || !ReferenceEquals(_analysisPreviewPlayer, player)) return;
                await StopAudioPreviewAsync();
                SetStatus($"A{track.Number} 试听完成");
            }, DispatcherPriority.Background);
            player.MediaFailed += (_, _) => Dispatcher.BeginInvoke(async () =>
            {
                if (!IsCurrentAudioPreview(generation, track) || !ReferenceEquals(_analysisPreviewPlayer, player)) return;
                await StopAudioPreviewAsync();
                SetStatus($"A{track.Number} 试听播放失败");
            }, DispatcherPriority.Background);
            player.Open(new Uri(previewPath, UriKind.Absolute));
        }
        catch (OperationCanceledException)
        {
            // A newer track, import, export, or window close cancelled this preview.
        }
        catch (Exception ex)
        {
            if (IsCurrentAudioPreview(generation, track))
            {
                SetStatus($"A{track.Number} 试听失败：{LimitText(ex.Message, 120)}");
                await StopAudioPreviewAsync();
            }
        }
        finally
        {
            if (ReferenceEquals(_analysisPreviewCancellation, cancellation))
            {
                _analysisPreviewCancellation = null;
                _analysisPreviewTask = null;
            }
            cancellation.Dispose();
        }
    }

    private bool IsCurrentAudioPreview(int generation, AudioTrackDraft track) =>
        generation == _analysisPreviewGeneration && ReferenceEquals(_analysisPreviewTrack, track) && !_isClosing;

    private static string? ReadAudioPreviewPath(JsonElement root)
    {
        var preview = FindObject(root, "preview");
        return preview is { } value ? FindString(value, "path") : null;
    }

    private static bool IsManagedAudioPreviewPath(string? path)
    {
        if (string.IsNullOrWhiteSpace(path) || !string.Equals(Path.GetExtension(path), ".wav", StringComparison.OrdinalIgnoreCase))
            return false;
        var directory = Path.GetFullPath(Path.Combine(Path.GetTempPath(), "SmartCut-Rust", "audio-preview"))
                        + Path.DirectorySeparatorChar;
        var fullPath = Path.GetFullPath(path);
        return fullPath.StartsWith(directory, StringComparison.OrdinalIgnoreCase)
               && Path.GetFileName(fullPath).StartsWith("smartcut-audio-preview-", StringComparison.Ordinal);
    }

    private async Task StopAudioPreviewAsync()
    {
        _analysisPreviewGeneration++;
        // Detach the old session's resources before awaiting a child process or file cleanup.
        // A second click may start a newer player while those awaits are outstanding.
        var cancellation = _analysisPreviewCancellation;
        var request = _analysisPreviewTask;
        var player = _analysisPreviewPlayer;
        var track = _analysisPreviewTrack;
        var path = _analysisPreviewPath;
        _analysisPreviewCancellation = null;
        _analysisPreviewTask = null;
        _analysisPreviewPlayer = null;
        _analysisPreviewTrack = null;
        _analysisPreviewPath = null;
        cancellation?.Cancel();
        if (track is not null) track.IsPreviewing = false;
        if (player is not null)
        {
            player.Stop();
            player.Close();
        }
        if (request is not null)
        {
            try { await request; }
            catch (OperationCanceledException) { }
            catch (Exception ex)
            {
                if (!_isClosing) SetStatus($"停止音轨试听时遇到错误：{LimitText(ex.Message, 100)}");
            }
        }

        if (!await DeleteManagedAudioPreviewAsync(path) && !_isClosing)
            SetStatus("试听文件仍被占用，超过 24 小时后会在下次试听时清理");
    }

    private static async Task<bool> DeleteManagedAudioPreviewAsync(string? path)
    {
        if (!IsManagedAudioPreviewPath(path)) return true;
        for (var attempt = 0; attempt < 8; attempt++)
        {
            try
            {
                File.Delete(path!);
                return true;
            }
            catch (IOException) when (attempt < 7)
            {
                await Task.Delay(100);
            }
            catch (UnauthorizedAccessException) when (attempt < 7)
            {
                await Task.Delay(100);
            }
            catch (IOException)
            {
                return false;
            }
            catch (UnauthorizedAccessException)
            {
                return false;
            }
        }
        return false;
    }

    private async void SelectAllAudioTracks_Click(object sender, RoutedEventArgs e) => await SetAudioTrackSelectionAsync(selected: true);

    private async void ClearAudioTracks_Click(object sender, RoutedEventArgs e) => await SetAudioTrackSelectionAsync(selected: false);

    private async Task SetAudioTrackSelectionAsync(bool selected)
    {
        if (AudioTracks.Count == 0) return;
        _suppressAudioSelectionEvents = true;
        try
        {
            foreach (var track in AudioTracks)
                track.IsSelected = selected;
        }
        finally
        {
            _suppressAudioSelectionEvents = false;
        }

        UpdateAudioTrackSelectionSummary();
        await SaveDraftQuietlyAsync();
    }

    private void UpdateAudioTrackSelectionSummary()
    {
        if (AudioTrackSelectionSummary is null) return;
        var selectedCount = AudioTracks.Count(track => track.IsSelected);
        AudioTrackSelectionSummary.Text = $"{selectedCount} / {AudioTracks.Count} 已选择";
    }

    private async void RefreshDiagnostics_Click(object sender, RoutedEventArgs e) => await RefreshDiagnosticsAsync(restoreConfiguredPaths: true);

    private async void ChooseCacheDirectory_Click(object sender, RoutedEventArgs e)
    {
        if (_isImporting)
        {
            SetStatus("素材导入完成后再更改缓存位置。");
            return;
        }

        var dialog = new OpenFolderDialog
        {
            Title = "选择缩略图缓存目录",
            Multiselect = false,
        };
        if (!string.IsNullOrWhiteSpace(_cacheDirectory) && Directory.Exists(_cacheDirectory))
            dialog.InitialDirectory = _cacheDirectory;
        if (dialog.ShowDialog(this) != true) return;

        await TrackCacheOperationAsync(() => PersistCacheDirectoryAsync(dialog.FolderName));
    }

    private async void ResetCacheDirectory_Click(object sender, RoutedEventArgs e)
    {
        if (_isImporting)
        {
            SetStatus("素材导入完成后再恢复默认缓存位置。");
            return;
        }
        await TrackCacheOperationAsync(() => PersistCacheDirectoryAsync(null));
    }

    private async void ClearThumbnailCache_Click(object sender, RoutedEventArgs e)
    {
        if (_isImporting)
        {
            SetStatus("素材导入完成后再清理缩略图缓存。");
            return;
        }

        var usage = _cacheBytes is { } bytes ? FormatByteCount(bytes) : "占用未知";
        var choice = MessageBox.Show(
            this,
            $"将清理当前缩略图缓存（当前统计 {usage}）。操作只删除缓存目录顶层由 SmartCut 命名的 JPG 文件，不会删除素材、草稿或导出文件。继续吗？",
            "清理缩略图缓存",
            MessageBoxButton.YesNo,
            MessageBoxImage.Warning);
        if (choice != MessageBoxResult.Yes) return;

        await TrackCacheOperationAsync(ClearThumbnailCacheAsync);
    }

    private async Task TrackCacheOperationAsync(Func<Task> operation)
    {
        if (_activeCacheTask is { IsCompleted: false })
        {
            SetStatus("正在执行另一项缓存操作，请稍候。");
            return;
        }

        var task = operation();
        _activeCacheTask = task;
        try
        {
            await task;
        }
        catch (Exception ex)
        {
            ShowError("缓存操作失败", ex.Message);
        }
        finally
        {
            if (ReferenceEquals(_activeCacheTask, task)) _activeCacheTask = null;
        }
    }

    private async Task PersistCacheDirectoryAsync(string? directory)
    {
        var arguments = directory is null
            ? new[] { "set-cache", "--default", "--json" }
            : new[] { "set-cache", "--directory", directory, "--json" };
        var result = await RunCliAsync(arguments, CancellationToken.None);
        using var document = ParseLastJson(result);
        if (result.ExitCode != 0 || document is null || !ReadOk(document.RootElement))
        {
            ShowCliFailure("无法保存缩略图缓存目录", result, document);
            return;
        }

        await RefreshDiagnosticsAsync();
        SetStatus(directory is null ? "已恢复默认缩略图缓存位置" : "缩略图缓存位置已保存");
    }

    private async Task ClearThumbnailCacheAsync()
    {
        ChooseCacheDirectoryButton.IsEnabled = false;
        ResetCacheDirectoryButton.IsEnabled = false;
        ClearThumbnailCacheButton.IsEnabled = false;
        try
        {
            if (_thumbnailTask is { IsCompleted: false })
            {
                SetStatus("正在结束封面生成并清理缩略图缓存…");
                await WaitForThumbnailAsync();
                if (!_mediaOpened)
                    PreviewPosterStatusText.Text = "封面缓存已清理；重新导入素材可重新生成。";
            }

            var result = await RunCliAsync(["clear-thumbnails", "--json"], CancellationToken.None);
            using var document = ParseLastJson(result);
            if (result.ExitCode != 0 || document is null || !ReadOk(document.RootElement))
            {
                ShowCliFailure("无法清理缩略图缓存", result, document);
                await RefreshDiagnosticsAsync();
                return;
            }

            var root = document.RootElement;
            UpdateStorageDetail(root);
            var deletedFiles = FindDouble(root, "deletedFiles") ?? 0;
            var freedBytes = FindDouble(root, "freedBytes") ?? 0;
            SetStatus($"已清理 {deletedFiles:F0} 个缩略图文件，释放 {FormatByteCount(freedBytes)}");
        }
        finally
        {
            var enabled = !_isClosing;
            ChooseCacheDirectoryButton.IsEnabled = enabled;
            ResetCacheDirectoryButton.IsEnabled = enabled;
            ClearThumbnailCacheButton.IsEnabled = enabled;
        }
    }

    private async Task RefreshDiagnosticsAsync(bool restoreConfiguredPaths = false)
    {
        if (!TryGetCli(out var cliPath))
        {
            ToolStatusDot.Fill = new SolidColorBrush(Color.FromRgb(217, 148, 49));
            ToolStatusText.Text = "等待 Rust 核心";
            ToolDetailText.Text = "未找到 smartcut-cli.exe。开发运行前请在仓库根目录执行 cargo build -p smartcut-cli。";
            StorageDetailText.Text = "未找到 Rust CLI，无法读取 SQLite 位置。缓存当前版本尚未实现。";
            SetStatus("Rust CLI 尚未构建");
            return;
        }

        var configRevision = _asrConfigRevision;
        SetStatus("正在检查 FFmpeg 与 ffprobe…");
        try
        {
            var result = await RunCliAsync(["diagnostics", "--json"], CancellationToken.None);
            var document = ParseLastJson(result);
            if (document is null || result.ExitCode != 0)
            {
                ToolStatusText.Text = "诊断读取失败";
                ToolDetailText.Text = result.Error.LastOrDefault() ?? "Rust 核心没有返回有效诊断。";
                StorageDetailText.Text = "Rust CLI 未返回有效的存储与缓存诊断。";
                SetStatus("媒体工具诊断失败");
                return;
            }

            var root = document.RootElement;
            if (!_restoredLegacyPreferences && FindPropertyByName(root, "legacyEditPreferences") is { } prefs)
                ApplyLegacyPreferences(prefs);
            var storage = FindPropertyByName(root, "storage");
            if (storage is null)
                StorageDetailText.Text = "当前 Rust CLI 未提供存储与缓存诊断。";
            else
                UpdateStorageDetail(root);
            if (restoreConfiguredPaths)
            {
                FfmpegPathBox.Text = FindConfiguredToolPath(root, "ffmpeg") ?? string.Empty;
                FfprobePathBox.Text = FindConfiguredToolPath(root, "ffprobe") ?? string.Empty;
                await RestoreAsrSettingsAsync(configRevision);
            }
            var hasFfmpeg = FindToolAvailable(root, "ffmpeg");
            var hasFfprobe = FindToolAvailable(root, "ffprobe");
            if (!hasFfmpeg || !hasFfprobe)
            {
                ToolStatusDot.Fill = new SolidColorBrush(Color.FromRgb(217, 148, 49));
                ToolStatusText.Text = hasFfmpeg || hasFfprobe ? "工具配置不完整" : "需要配置工具";
                ToolDetailText.Text = "导入与手动编辑可继续。导出前请配置 ffmpeg.exe 和 ffprobe.exe，或打开 FFmpeg 官方下载页。";
                ToolDetailText.Foreground = new SolidColorBrush(Color.FromRgb(138, 106, 52));
            }
            else
            {
                var encoders = FindPropertyByName(root, "outputEncoders");
                var encodersChecked = encoders is { } encoderObjectForCheck ? FindBoolean(encoderObjectForCheck, "checked") : null;
                var encoderCheckError = encoders is { } encoderObjectForError ? FindString(encoderObjectForError, "error") : null;
                var hasLibx264 = encoders is { } encoderObject ? FindBoolean(encoderObject, "h264Libx264") : null;
                var hasAac = encoders is { } encoderObjectForAac ? FindBoolean(encoderObjectForAac, "aac") : null;
                var encodersReady = encoders is { } encoderObjectForReady ? FindBoolean(encoderObjectForReady, "ready") : null;
                if (hasLibx264 == true && hasAac == true && encodersReady == true)
                {
                    ToolStatusDot.Fill = new SolidColorBrush(Color.FromRgb(54, 166, 111));
                    ToolStatusText.Text = "导出就绪";
                    ToolDetailText.Text = $"ffmpeg：{ResolveToolLabel(root, "ffmpeg")}\nffprobe：{ResolveToolLabel(root, "ffprobe")}\n编码器：H.264（libx264）、AAC";
                    ToolDetailText.Foreground = new SolidColorBrush(Color.FromRgb(75, 126, 95));
                }
                else
                {
                    ToolStatusDot.Fill = new SolidColorBrush(Color.FromRgb(217, 148, 49));
                    ToolStatusText.Text = encodersChecked == false ? "编码器检查失败" : "导出编码器未就绪";
                    var missingEncoders = new List<string>();
                    if (encodersChecked == true && hasLibx264 == false) missingEncoders.Add("H.264/libx264");
                    if (encodersChecked == true && hasAac == false) missingEncoders.Add("AAC");

                    if (encodersChecked == false)
                    {
                        ToolDetailText.Text = $"无法读取 FFmpeg 编码器清单：{encoderCheckError ?? "未知错误"}。当前无法确认导出是否就绪，请检查所选 FFmpeg 后刷新诊断。";
                    }
                    else if (missingEncoders.Count > 0)
                    {
                        ToolDetailText.Text = $"已检测到 ffmpeg 与 ffprobe，但缺少 {string.Join("、", missingEncoders)} 编码器。当前导出不可用；请安装包含所需编码器的 FFmpeg 构建后刷新诊断。";
                    }
                    else if (hasLibx264 is null || hasAac is null || encodersReady is null)
                    {
                        ToolDetailText.Text = "已检测到 ffmpeg 与 ffprobe，但 Rust CLI 未提供完整的 H.264/libx264、AAC 编码器诊断。暂不能确认导出就绪，请更新 smartcut-cli 后刷新诊断。";
                    }
                    else
                    {
                        ToolDetailText.Text = "已检测到 libx264 与 AAC，但 FFmpeg 编码器检查未就绪。当前导出不可用，请检查 FFmpeg 构建后刷新诊断。";
                    }
                    ToolDetailText.Foreground = new SolidColorBrush(Color.FromRgb(138, 106, 52));
                }
            }
            SetStatus("媒体工具诊断完成");
        }
        catch (Exception ex)
        {
            ToolStatusText.Text = "诊断不可用";
            ToolDetailText.Text = ex.Message;
            StorageDetailText.Text = "读取状态库或缓存位置失败。";
            SetStatus("媒体工具诊断失败");
        }
    }

    private async void AddKeep_Click(object sender, RoutedEventArgs e)
    {
        if (_durationSeconds <= 0)
        {
            SetStatus("先导入并探测视频，才能添加保留区间");
            return;
        }

        var start = Math.Clamp(SeekSlider.Value, 0, Math.Max(0, _durationSeconds - 0.1));
        var end = Math.Min(_durationSeconds, start + 5);
        if (end - start < 0.1)
        {
            start = Math.Max(0, _durationSeconds - 5);
            end = _durationSeconds;
        }
        Keeps.Add(new KeepSegment { Number = Keeps.Count + 1, StartSeconds = start, EndSeconds = end });
        await SaveDraftQuietlyAsync();
        RefreshKeepSummary();
    }

    private async void RemoveKeep_Click(object sender, RoutedEventArgs e)
    {
        if (KeepGrid.SelectedItem is not KeepSegment selected)
        {
            SetStatus("选择一个保留区间后再移除");
            return;
        }
        Keeps.Remove(selected);
        RenumberKeeps();
        RefreshKeepSummary();
        await SaveDraftQuietlyAsync();
    }

    private async void KeepAll_Click(object sender, RoutedEventArgs e)
    {
        if (_durationSeconds <= 0) return;
        Keeps.Clear();
        Keeps.Add(new KeepSegment { Number = 1, StartSeconds = 0, EndSeconds = _durationSeconds });
        RefreshKeepSummary();
        await SaveDraftQuietlyAsync();
    }

    private async void KeepGrid_CellEditEnding(object sender, DataGridCellEditEndingEventArgs e)
    {
        await Dispatcher.InvokeAsync(() =>
        {
            KeepGrid.CommitEdit(DataGridEditingUnit.Row, true);
            RefreshKeepSummary();
        }, DispatcherPriority.Background);
        await SaveDraftQuietlyAsync();
    }

    private void KeepGrid_BeginningEdit(object sender, DataGridBeginningEditEventArgs e)
    {
        if (e.Column.DisplayIndex is 1 or 2)
            SeekSlider.Value = Math.Clamp(((KeepSegment)e.Row.Item).StartSeconds, 0, SeekSlider.Maximum);
    }

    private async void AddSubtitle_Click(object sender, RoutedEventArgs e)
    {
        if (_durationSeconds <= 0)
        {
            SetStatus("先导入并探测视频，才能添加字幕");
            return;
        }
        var start = Math.Clamp(SeekSlider.Value, 0, Math.Max(0, _durationSeconds - 0.1));
        var end = Math.Min(_durationSeconds, start + 3);
        if (end - start < 0.1) { start = Math.Max(0, _durationSeconds - 3); end = _durationSeconds; }
        var subtitle = new SubtitleDraft { StartSeconds = start, EndSeconds = end, Text = "" };
        Subtitles.Add(subtitle);
        SortSubtitles();
        SubtitleGrid.SelectedItem = subtitle;
        SubtitleGrid.CurrentCell = new DataGridCellInfo(subtitle, SubtitleGrid.Columns[2]);
        SubtitleGrid.ScrollIntoView(subtitle);
        SubtitleGrid.Focus();
        SubtitleGrid.BeginEdit();
        await SaveDraftQuietlyAsync();
    }

    private async void SubtitleGrid_CellEditEnding(object sender, DataGridCellEditEndingEventArgs e)
    {
        await Dispatcher.InvokeAsync(SortSubtitles, DispatcherPriority.Background);
        await SaveDraftQuietlyAsync();
    }

    private void SortSubtitles()
    {
        var ordered = Subtitles.OrderBy(subtitle => subtitle.StartSeconds)
            .ThenBy(subtitle => subtitle.EndSeconds)
            .ToArray();
        if (ordered.SequenceEqual(Subtitles)) return;
        for (var targetIndex = 0; targetIndex < ordered.Length; targetIndex++)
        {
            var currentIndex = Subtitles.IndexOf(ordered[targetIndex]);
            if (currentIndex != targetIndex)
                Subtitles.Move(currentIndex, targetIndex);
        }
    }

    private async void RemoveSubtitle_Click(object sender, RoutedEventArgs e)
    {
        if (SubtitleGrid.SelectedItem is not SubtitleDraft selected)
        {
            SetStatus("选择一条字幕后再移除");
            return;
        }
        Subtitles.Remove(selected);
        await SaveDraftQuietlyAsync();
    }

    private async void ChooseFfmpeg_Click(object sender, RoutedEventArgs e)
    {
        var dialog = NewExecutableDialog("选择 ffmpeg.exe", "ffmpeg.exe");
        if (dialog.ShowDialog(this) == true)
        {
            FfmpegPathBox.Text = dialog.FileName;
            if (string.IsNullOrWhiteSpace(FfprobePathBox.Text))
            {
                var sibling = Path.Combine(Path.GetDirectoryName(dialog.FileName) ?? "", "ffprobe.exe");
                if (File.Exists(sibling)) FfprobePathBox.Text = sibling;
            }
            await PersistToolSettingsAsync();
        }
    }

    private async void ChooseFfprobe_Click(object sender, RoutedEventArgs e)
    {
        var dialog = NewExecutableDialog("选择 ffprobe.exe", "ffprobe.exe");
        if (dialog.ShowDialog(this) == true)
        {
            FfprobePathBox.Text = dialog.FileName;
            if (string.IsNullOrWhiteSpace(FfmpegPathBox.Text))
            {
                var sibling = Path.Combine(Path.GetDirectoryName(dialog.FileName) ?? "", "ffmpeg.exe");
                if (File.Exists(sibling)) FfmpegPathBox.Text = sibling;
            }
            await PersistToolSettingsAsync();
        }
    }

    private async void SaveTools_Click(object sender, RoutedEventArgs e)
    {
        await PersistToolSettingsAsync();
    }

    private void OpenFfmpegSite_Click(object sender, RoutedEventArgs e)
    {
        try
        {
            Process.Start(new ProcessStartInfo("https://ffmpeg.org/download.html") { UseShellExecute = true });
        }
        catch (Exception ex)
        {
            ShowError("无法打开浏览器", ex.Message);
        }
    }

    private void FocusTools_Click(object sender, RoutedEventArgs e)
    {
        ToolsCard.BringIntoView();
        FfmpegPathBox.Focus();
    }

    private void ChooseOutput_Click(object sender, RoutedEventArgs e)
    {
        var dialog = new SaveFileDialog
        {
            Title = "选择 MP4 成片位置",
            Filter = "MP4 视频|*.mp4",
            DefaultExt = ".mp4",
            AddExtension = true,
            OverwritePrompt = true,
            FileName = string.IsNullOrWhiteSpace(OutputPathBox.Text) ? "剪辑成片.mp4" : Path.GetFileName(OutputPathBox.Text),
            InitialDirectory = _sourcePath is null ? Environment.GetFolderPath(Environment.SpecialFolder.MyVideos) : Path.GetDirectoryName(_sourcePath),
        };
        if (dialog.ShowDialog(this) == true)
        {
            OutputPathBox.Text = dialog.FileName;
            SetStatus($"导出位置：{dialog.FileName}");
        }
    }

    private async void Export_Click(object sender, RoutedEventArgs e)
    {
        if (_activeExportTask is not null) return;
        var activeExport = ExportAsync();
        _activeExportTask = activeExport;
        try
        {
            await activeExport;
        }
        catch (Exception ex)
        {
            if (!_isClosing)
                ShowError("导出遇到错误", ex.Message);
        }
        finally
        {
            if (ReferenceEquals(_activeExportTask, activeExport))
                _activeExportTask = null;
        }
    }

    private async Task ExportAsync()
    {
        await StopSoundAnalysisAsync();
        if (_activeTranscriptionTask is { IsCompleted: false })
            await StopTranscriptionAsync();
        if (!TryValidatePlan(out var validationMessage))
        {
            ShowError("剪辑计划需要调整", validationMessage);
            return;
        }

        var outputPath = OutputPathBox.Text.Trim();
        var srtPath = Path.ChangeExtension(outputPath, ".srt");
        var outputDirectory = Path.GetDirectoryName(outputPath);
        if (string.IsNullOrWhiteSpace(outputDirectory) || !Directory.Exists(outputDirectory))
        {
            ShowError("输出目录不存在", "请选择一个已经存在且可写入的文件夹。");
            return;
        }
        if (!File.Exists(FfmpegPathBox.Text.Trim()) && !string.IsNullOrWhiteSpace(FfmpegPathBox.Text))
        {
            ShowError("找不到 ffmpeg.exe", "检查媒体工具路径，或重新选择 ffmpeg.exe。");
            return;
        }

        await StopAudioPreviewAsync();
        _exportCancellation = new CancellationTokenSource();
        var cancellationToken = _exportCancellation.Token;
        ExportButton.IsEnabled = false;
        CancelExportButton.IsEnabled = true;
        SetExportEditingEnabled(false);
        ExportProgress.Visibility = Visibility.Visible;
        ExportProgress.Value = 0;
        ExportStatusText.Text = "正在保存剪辑计划…";
        SetStatus("已提交剪辑计划");

        var exportSucceeded = false;
        try
        {
            string planPath;
            CliResult export;
            await _draftSaveLock.WaitAsync(cancellationToken);
            try
            {
                CommitGridEdits();
                planPath = await WritePlanFileAsync(outputPath, srtPath);
                var save = await RunCliAsync(WithToolPaths(["save-plan", "--plan", planPath, "--expected-revision", _planRevision.ToString(System.Globalization.CultureInfo.InvariantCulture), "--json"]), cancellationToken);
                using var saveDoc = ParseLastJson(save);
                if (save.ExitCode != 0 || saveDoc is null || !ReadOk(saveDoc.RootElement))
                {
                    ShowCliFailure("无法保存剪辑计划", save, saveDoc);
                    return;
                }
                _planRevision = saveDoc.RootElement.GetProperty("plan").GetProperty("revision").GetUInt64();
                _jobId = FindString(saveDoc.RootElement, "jobId", "job_id", "id") ?? _jobId;
                planPath = await WritePlanFileAsync(outputPath, srtPath);

                ExportStatusText.Text = "正在导出视频和字幕…";
                export = await RunCliAsync(
                    WithToolPaths(["export", "--plan", planPath, "--expected-revision", _planRevision.ToString(System.Globalization.CultureInfo.InvariantCulture), "--json"]),
                    cancellationToken,
                    HandleProgressLine);
            }
            finally
            {
                _draftSaveLock.Release();
            }

            using var exportDoc = ParseLastJson(export);
            if (export.ExitCode != 0 || exportDoc is null || !ReadOk(exportDoc.RootElement))
            {
                ShowCliFailure("导出未完成", export, exportDoc);
                ExportStatusText.Text = "导出未完成；任务计划已保留，可调整后重试。";
                return;
            }

            exportSucceeded = true;
            ExportProgress.Value = 100;
            var warnings = ReadExportWarnings(exportDoc.RootElement);
            ExportStatusText.Text = warnings.Length == 0
                ? $"导出完成：{Path.GetFileName(outputPath)} 与 {Path.GetFileName(srtPath)}"
                : $"导出完成，{warnings.Length} 行字幕需要复核";
            SetStatus(warnings.Length == 0 ? "成片与字幕已交付" : "成片已交付，字幕需复核");
            if (!_isClosing)
                await RefreshJobsAsync(cancellationToken);
            var warningDetails = warnings.Length == 0
                ? string.Empty
                : $"\n\n需要复核：\n{string.Join("\n", warnings.Select(FormatExportWarning))}";
            if (warnings.Length > 0)
                FocusSubtitleWarning(warnings[0]);
            if (!_isClosing)
            {
                MessageBox.Show(this,
                    $"MP4 与 SRT 已通过导出流程。\n\n视频：{outputPath}\n字幕：{srtPath}{warningDetails}",
                    warnings.Length == 0 ? "导出完成" : "导出完成，需要复核字幕",
                    MessageBoxButton.OK,
                    warnings.Length == 0 ? MessageBoxImage.Information : MessageBoxImage.Warning);
            }
        }
        catch (OperationCanceledException)
        {
            if (!_isClosing)
            {
                ExportStatusText.Text = exportSucceeded
                    ? "导出完成；后续任务刷新已取消。"
                    : "导出已取消。可在最近任务中恢复剪辑计划。";
                SetStatus(exportSucceeded ? "成片与字幕已交付" : "当前导出已取消");
                await RefreshJobsAsync();
            }
        }
        catch (Exception ex)
        {
            if (!_isClosing)
            {
                ExportStatusText.Text = "导出遇到错误，剪辑计划已保留。";
                SetStatus("导出失败");
                ShowError("导出遇到错误", ex.Message);
            }
        }
        finally
        {
            _exportCancellation?.Dispose();
            _exportCancellation = null;
            SetExportEditingEnabled(!_isClosing);
            ExportButton.IsEnabled = !_isClosing;
            CancelExportButton.IsEnabled = false;
        }
    }

    private void CancelExport_Click(object sender, RoutedEventArgs e)
    {
        if (_exportCancellation is null) return;
        CancelExportButton.IsEnabled = false;
        ExportStatusText.Text = "正在请求取消，等待 Rust 清理本次临时文件…";
        SetStatus("正在安全停止当前导出");
        _exportCancellation.Cancel();
    }

    private void SetExportEditingEnabled(bool enabled)
    {
        UIElement[] editingControls =
        [
            RefreshDiagnosticsButton,
            SidebarRecentJobsButton,
            SidebarToolsButton,
            SidebarImportButton,
            HeaderImportButton,
            KeepAllButton,
            RemoveKeepButton,
            AddKeepButton,
            KeepGrid,
            SaveToolsButton,
            FfmpegPathBox,
            ChooseFfmpegButton,
            FfprobePathBox,
            ChooseFfprobeButton,
            OpenFfmpegSiteButton,
            AddSubtitleButton,
            RemoveSubtitleButton,
            SubtitleGrid,
            ChooseOutputButton,
            RefreshJobsButton,
            HistoryButton,
            JobsList,
            AudioTracksList,
            SelectAllAudioTracksButton,
            ClearAudioTracksButton,
        ];
        foreach (var control in editingControls)
            control.IsEnabled = enabled;
        _editorEnabled = enabled;
        UpdateTranscriptionControls();
    }

    private async void RefreshJobs_Click(object sender, RoutedEventArgs e) => await RefreshJobsAsync();

    private async Task RefreshJobsAsync(CancellationToken cancellationToken = default)
    {
        if (_isClosing) return;
        if (!TryGetCli(out _)) return;
        try
        {
            var result = await RunCliAsync(["list-jobs", "--json"], cancellationToken);
            using var document = ParseLastJson(result);
            if (result.ExitCode != 0 || document is null) return;
            var array = FindArray(document.RootElement, "jobs", "items", "tasks")
                        ?? (document.RootElement.ValueKind == JsonValueKind.Array ? document.RootElement : default);
            if (array.ValueKind != JsonValueKind.Array) return;

            var jobs = new List<JobItem>();
            foreach (var item in array.EnumerateArray())
            {
                var id = FindString(item, "jobId", "job_id", "id");
                if (string.IsNullOrWhiteSpace(id)) continue;
                var source = FindString(item, "sourcePath", "source_path", "title", "name") ?? "未命名任务";
                var title = Path.GetFileName(source);
                if (string.IsNullOrWhiteSpace(title)) title = source;
                var state = FindString(item, "status", "state") ?? "已保存";
                var updated = FindString(item, "updatedAt", "updated_at", "createdAt", "created_at");
                jobs.Add(new JobItem { Id = id, Title = title, Detail = string.IsNullOrWhiteSpace(updated) ? state : $"{state} · {updated}" });
            }
            JobsList.ItemsSource = jobs;
        }
        catch (Exception ex)
        {
            if (!_isClosing && ex is not OperationCanceledException)
                SetStatus($"读取最近任务失败：{ex.Message}");
        }
    }

    private async void JobsList_MouseDoubleClick(object sender, MouseButtonEventArgs e)
    {
        if (JobsList.SelectedItem is JobItem job) await RestoreJobAsync(job);
    }

    private async Task<bool> RestoreJobAsync(JobItem job)
    {
        if (_restoringPlan || _isClosing || _closePending || _isImporting || _activeExportTask is { IsCompleted: false }) return false;
        _restoringPlan = true;
        SetExportEditingEnabled(false);
        ExportButton.IsEnabled = false;
        try
        {
            await StopSoundAnalysisAsync();
            await StopTranscriptionAsync();
            SetStatus($"正在恢复 {job.Title}…");
            var result = await RunCliAsync(["load-plan", "--id", job.Id, "--json"], CancellationToken.None);
            using var document = ParseLastJson(result);
            if (result.ExitCode != 0 || document is null || !ReadOk(document.RootElement))
            {
                ShowCliFailure("无法恢复任务", result, document);
                return false;
            }

            var planElement = FindObject(document.RootElement, "plan") ?? document.RootElement;
            var plan = JsonSerializer.Deserialize<PlanDto>(planElement.GetRawText(), JsonOptions);
            if (plan is null || string.IsNullOrWhiteSpace(plan.SourcePath))
            {
                ShowError("任务数据不完整", "已保存的任务没有有效素材路径。");
                return false;
            }
            if (!File.Exists(plan.SourcePath))
            {
                ShowError("素材已不可用", $"任务引用的素材文件不存在，无法恢复剪辑计划：\n{plan.SourcePath}");
                return false;
            }

            var changedSource = !string.Equals(_sourcePath, plan.SourcePath, StringComparison.OrdinalIgnoreCase);
            if (changedSource)
            {
                var imported = await ImportMediaAsync(plan.SourcePath, forRestore: true);
                if (!imported) return false;
            }
            await StopTranscriptionAsync();
            _jobId = plan.JobId ?? job.Id;
            _planRevision = plan.Revision;
            RestoreManualLocks(plan.Locked ?? []);
            ClearSoundEvidence();
            ClearTranscript("正在查找此任务的转写证据…");
            var missingAnalysisTrack = plan.AnalysisAudioStreamIndex is { } savedAnalysisIndex
                                       && AudioTracks.Count > 0
                                       && AudioTracks.All(track => track.StreamIndex != savedAnalysisIndex);
            var analysisStreamIndex = plan.AnalysisAudioStreamIndex is { } configuredAnalysisIndex
                                      && AudioTracks.Any(track => track.StreamIndex == configuredAnalysisIndex)
                ? configuredAnalysisIndex
                : AudioTracks.FirstOrDefault()?.StreamIndex;
            _suppressAudioSelectionEvents = true;
            try
            {
                var selectedAudioStreams = plan.OutputAudioStreamIndices;
                foreach (var track in AudioTracks)
                {
                    track.IsSelected = selectedAudioStreams is null || selectedAudioStreams.Contains(track.StreamIndex);
                    track.IsAnalysisSelected = analysisStreamIndex == track.StreamIndex;
                }
            }
            finally
            {
                _suppressAudioSelectionEvents = false;
            }
            UpdateAudioTrackSelectionSummary();
            Keeps.Clear();
            SetContinuousChoices(plan.ContinuousAudio);
            foreach (var segment in plan.Keep.OrderBy(segment => segment.StartSeconds))
                Keeps.Add(new KeepSegment { Number = Keeps.Count + 1, StartSeconds = segment.StartSeconds, EndSeconds = segment.EndSeconds });
            _appliedEvidence = plan.CutReview;
            Subtitles.ReplaceAll(plan.Subtitles.OrderBy(item => item.StartSeconds).ThenBy(item => item.EndSeconds)
                .Select(item => new SubtitleDraft { StartSeconds = item.StartSeconds, EndSeconds = item.EndSeconds, Text = item.Text, Words = item.Words }).ToArray());
            if (!string.IsNullOrWhiteSpace(plan.OutputPath)) OutputPathBox.Text = plan.OutputPath;
            RefreshKeepSummary();
            SetStatus(missingAnalysisTrack
                ? $"已恢复 {job.Title} 的剪辑计划；原分析轨已不存在，已改用 A1"
                : $"已恢复 {job.Title} 的剪辑计划");
            await StartTranscriptionAsync(cacheOnly: true);
            return true;
        }
        catch (Exception ex)
        {
            ShowError("恢复任务失败", ex.Message);
            return false;
        }
        finally
        {
            _restoringPlan = false;
            var enabled = !_isClosing && !_closePending && !_isImporting && _activeExportTask is not { IsCompleted: false };
            SetExportEditingEnabled(enabled);
            ExportButton.IsEnabled = enabled;
        }
    }

    private void JobsList_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        if (JobsList.SelectedItem is JobItem item)
            BottomStatusText.Text = $"任务：{item.Title}";
    }

    private void Play_Click(object sender, RoutedEventArgs e)
    {
        if (PreviewElement.Source is null) return;
        try
        {
            if (PreviewElement.CanPause && PlayButton.Content?.ToString() == "Ⅱ")
            {
                PreviewElement.Pause();
                PlayButton.Content = "▶";
                _previewTimer.Stop();
            }
            else
            {
                PreviewElement.Play();
                PlayButton.Content = "Ⅱ";
                _previewTimer.Start();
            }
        }
        catch (InvalidOperationException ex)
        {
            SetStatus($"当前素材无法预览：{ex.Message}");
        }
    }

    private void PreviewElement_MediaOpened(object sender, RoutedEventArgs e)
    {
        _mediaOpened = true;
        _mediaFailed = false;
        PreviewPosterOverlay.Visibility = Visibility.Collapsed;
        // Editing and evidence share the ffprobe source clock, including delayed/multiple streams.
        SeekSlider.Maximum = Math.Max(1, _durationSeconds);
        UpdatePreviewTime();
        SetStatus("素材预览已就绪");
    }

    private void PreviewElement_MediaFailed(object sender, ExceptionRoutedEventArgs e)
    {
        _mediaOpened = false;
        _mediaFailed = true;
        SetStatus("Windows 当前缺少此视频的预览解码器；媒体导出仍由 FFmpeg 处理");
        PreviewPosterOverlay.Visibility = Visibility.Visible;
        PreviewPosterStatusText.Text = PreviewPoster.Source is null
            ? "系统预览解码器不可用，正在尝试生成封面帧…"
            : "系统预览解码器不可用，已显示封面帧";
    }

    private void SeekSlider_ValueChanged(object sender, RoutedPropertyChangedEventArgs<double> e)
    {
        if (_mediaOpened && PreviewElement.NaturalDuration.HasTimeSpan)
        {
            try { PreviewElement.Position = TimeSpan.FromSeconds(SeekSlider.Value); }
            catch (InvalidOperationException) { }
        }
        UpdatePreviewTime();
    }

    private void UpdatePreviewTime()
    {
        var current = _mediaOpened ? PreviewElement.Position.TotalSeconds : SeekSlider.Value;
        PreviewTimeText.Text = $"{FormatClock(current)} / {FormatClock(_durationSeconds)}";
    }

    private async Task<bool> SaveDraftQuietlyAsync(CancellationToken cancellationToken = default, CandidateWrite? candidate = null)
    {
        if (string.IsNullOrWhiteSpace(_sourcePath) || _durationSeconds <= 0 || _isClosing) return true;
        await _draftSaveLock.WaitAsync(cancellationToken);
        try
        {
            if (_isClosing) return true;
            CommitGridEdits();
            SortSubtitles();
            var planPath = await WritePlanFileAsync(OutputPathBox.Text, Path.ChangeExtension(OutputPathBox.Text, ".srt"), candidate);
            cancellationToken.ThrowIfCancellationRequested();
            var result = await RunCliAsync(WithToolPaths(["save-plan", "--plan", planPath, "--expected-revision", _planRevision.ToString(System.Globalization.CultureInfo.InvariantCulture), "--json"]), cancellationToken);
            using var document = ParseLastJson(result);
            if (result.ExitCode == 0 && document is not null && ReadOk(document.RootElement))
            {
                var saved = document.RootElement.GetProperty("plan");
                _planRevision = saved.GetProperty("revision").GetUInt64();
                if (candidate is null && !saved.TryGetProperty("cutReview", out _))
                    _appliedEvidence = null;
                _jobId = FindString(document.RootElement, "jobId", "job_id", "id") ?? _jobId;
                return true;
            }
            var failure = document is null ? null : FindObject(document.RootElement, "error");
            if (failure is { } reason)
                SetStatus((FindString(reason, "message") ?? "计划尚未保存") + (FindString(reason, "code") == "revision_conflict" ? "。可在最近任务重新打开最新修订。" : ""));
            return false;
        }
        catch (Exception ex)
        {
            cancellationToken.ThrowIfCancellationRequested();
            if (!_isClosing)
                SetStatus($"计划暂未保存到任务库：{ex.Message}");
            return false;
        }
        finally
        {
            _draftSaveLock.Release();
        }
    }

    private async Task<string> WritePlanFileAsync(string outputPath, string srtPath, CandidateWrite? candidate = null)
    {
        if (string.IsNullOrWhiteSpace(_sourcePath)) throw new InvalidOperationException("尚未选择素材。");
        var directory = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "SmartCut-Rust", "staging");
        Directory.CreateDirectory(directory);
        var id = string.IsNullOrWhiteSpace(_jobId) ? Guid.NewGuid().ToString("N") : _jobId;
        _jobId = id;
        var path = Path.Combine(directory, $"plan-{_sessionFile}.json");
        var keep = candidate?.Keep ?? Keeps.OrderBy(segment => segment.StartSeconds)
            .Select(segment => new KeepDto(segment.StartSeconds, segment.EndSeconds)).ToArray();
        var track = AudioTracks.FirstOrDefault(t => t.IsAnalysisSelected)?.StreamIndex;
        var plan = new PlanDto(
            SchemaVersion: ContinuousTrackBox.SelectedItem is ContinuousOption { Stream: not null } ? 4 : 3,
            JobId: id,
            SourcePath: _sourcePath,
            DurationSeconds: _durationSeconds,
            OutputPath: outputPath?.Trim() ?? string.Empty,
            SrtPath: srtPath?.Trim() ?? string.Empty,
            Keep: keep,
            CutReview: candidate is null ? CurrentEvidence(id, _sourcePath, keep, track) : candidate.Review,
            Subtitles: Subtitles
                .Where(subtitle => !string.IsNullOrWhiteSpace(subtitle.Text))
                .OrderBy(subtitle => subtitle.StartSeconds)
                .ThenBy(subtitle => subtitle.EndSeconds)
                .Select(subtitle => new SubtitleDto(subtitle.StartSeconds, subtitle.EndSeconds, subtitle.Text, subtitle.Words ?? [])).ToArray(),
            OutputAudioStreamIndices: AudioTracks.Where(track => track.IsSelected)
                .Select(track => track.StreamIndex).ToArray(),
            AnalysisAudioStreamIndex: AudioTracks.FirstOrDefault(track => track.IsAnalysisSelected)?.StreamIndex,
            Locked: _manualLocks,
            ContinuousAudio: ReadContinuousClock());

        var tempPath = path + ".tmp";
        await File.WriteAllTextAsync(tempPath, JsonSerializer.Serialize(plan, JsonOptions));
        File.Move(tempPath, path, overwrite: true);
        return path;
    }

    private bool TryValidatePlan(out string message)
    {
        CommitGridEdits();
        try { _ = ReadContinuousClock(); }
        catch (InvalidDataException ex) { message = ex.Message; return false; }
        SortSubtitles();
        if (string.IsNullOrWhiteSpace(_sourcePath) || !File.Exists(_sourcePath))
        {
            message = "先导入一个仍然存在的视频文件。";
            return false;
        }
        if (_durationSeconds <= 0)
        {
            message = "无法读取素材时长，请检查 ffprobe 配置后重新导入。";
            return false;
        }
        if (Keeps.Count == 0)
        {
            message = "至少需要一个保留区间。若要保留整段，请点“整段保留”。";
            return false;
        }
        if (string.IsNullOrWhiteSpace(OutputPathBox.Text) || !Path.IsPathFullyQualified(OutputPathBox.Text))
        {
            message = "请选择成片 MP4 的保存位置。";
            return false;
        }

        var ordered = Keeps.OrderBy(segment => segment.StartSeconds).ToArray();
        for (var i = 0; i < ordered.Length; i++)
        {
            var segment = ordered[i];
            if (!double.IsFinite(segment.StartSeconds) || !double.IsFinite(segment.EndSeconds)
                || segment.StartSeconds < 0 || segment.EndSeconds > _durationSeconds + 0.001
                || segment.EndSeconds <= segment.StartSeconds)
            {
                message = $"第 {i + 1} 个区间无效。时间需满足 0 ≤ 开始 < 结束 ≤ {_durationSeconds:F3} 秒。";
                return false;
            }
            if (i > 0 && segment.StartSeconds < ordered[i - 1].EndSeconds - 0.001)
            {
                message = $"第 {i} 与第 {i + 1} 个区间发生重叠。请调整时间后再导出。";
                return false;
            }
        }

        foreach (var subtitle in Subtitles)
        {
            if (string.IsNullOrWhiteSpace(subtitle.Text))
            {
                message = "字幕内容不能为空；删除空白字幕行，或输入对应文字。";
                return false;
            }
            if (!double.IsFinite(subtitle.StartSeconds) || !double.IsFinite(subtitle.EndSeconds)
                || subtitle.StartSeconds < 0 || subtitle.EndSeconds <= subtitle.StartSeconds
                || subtitle.EndSeconds > _durationSeconds + 0.001)
            {
                message = "字幕时间无效。请检查开始、结束时间，并确保它们位于素材范围内。";
                return false;
            }
        }

        message = string.Empty;
        return true;
    }

    private void CommitGridEdits()
    {
        KeepGrid.CommitEdit(DataGridEditingUnit.Cell, true);
        KeepGrid.CommitEdit(DataGridEditingUnit.Row, true);
        SubtitleGrid.CommitEdit(DataGridEditingUnit.Cell, true);
        SubtitleGrid.CommitEdit(DataGridEditingUnit.Row, true);
    }

    private void RefreshKeepSummary()
    {
        RenumberKeeps();
        var retained = Keeps.Sum(segment => Math.Max(0, segment.EndSeconds - segment.StartSeconds));
        var ratio = _durationSeconds > 0 ? retained / _durationSeconds * 100 : 0;
        KeepSummaryText.Text = $"{Keeps.Count} 段 · 共 {FormatDuration(retained)} · 原素材的 {ratio:F0}% · 左闭右开区间";
    }

    private void RenumberKeeps()
    {
        for (var i = 0; i < Keeps.Count; i++) Keeps[i].Number = i + 1;
        KeepGrid.Items.Refresh();
    }

    private async Task<CliResult> RunCliAsync(
        IReadOnlyList<string> arguments,
        CancellationToken cancellationToken,
        Action<string>? onOutput = null)
    {
        if (!TryGetCli(out var cliPath))
            throw new FileNotFoundException("未找到 smartcut-cli.exe。请在仓库根目录运行 cargo build -p smartcut-cli。", cliPath);
        var client = new CliClient(cliPath);
        return await client.RunAsync(
            arguments,
            line =>
            {
                if (onOutput is not null)
                    Dispatcher.BeginInvoke(() => onOutput(line), DispatcherPriority.Background);
            },
            line => Dispatcher.BeginInvoke(() => BottomStatusText.Text = $"Rust：{line}", DispatcherPriority.Background),
            cancellationToken);
    }

    private List<string> WithToolPaths(List<string> arguments)
    {
        if (!string.IsNullOrWhiteSpace(FfmpegPathBox.Text))
        {
            arguments.Add("--ffmpeg");
            arguments.Add(FfmpegPathBox.Text.Trim());
        }
        if (!string.IsNullOrWhiteSpace(FfprobePathBox.Text))
        {
            arguments.Add("--ffprobe");
            arguments.Add(FfprobePathBox.Text.Trim());
        }
        return arguments;
    }

    private void HandleProgressLine(string line)
    {
        try
        {
            using var document = JsonDocument.Parse(line);
            var root = document.RootElement;
            if (!string.Equals(FindString(root, "event", "type"), "progress", StringComparison.OrdinalIgnoreCase)) return;
            var percent = FindDouble(root, "percent", "progress") ?? 0;
            var stage = FindString(root, "stage") ?? "导出中";
            var message = FindString(root, "message");
            ExportProgress.Value = Math.Clamp(percent, 0, 100);
            ExportStatusText.Text = string.IsNullOrWhiteSpace(message) ? $"{stage} · {percent:F0}%" : $"{stage} · {percent:F0}% · {message}";
            SetStatus(ExportStatusText.Text);
        }
        catch (JsonException) { }
    }

    private void ShowCliFailure(string title, CliResult result, JsonDocument? document)
    {
        var root = document?.RootElement;
        var error = root is { } rootElement ? FindObject(rootElement, "error") : null;
        var message = error is { } errorObject
            ? FindString(errorObject, "message", "detail", "description")
            : null;
        if (root is { } responseRoot)
            message ??= FindString(responseRoot, "message", "detail", "error");
        message ??= result.Error.LastOrDefault(line => !string.IsNullOrWhiteSpace(line));
        message ??= result.Output.LastOrDefault(line => !string.IsNullOrWhiteSpace(line));
        message ??= $"Rust CLI 返回代码 {result.ExitCode}。";
        ShowError(title, message);
    }

    private ExportWarning[] ReadExportWarnings(JsonElement root)
    {
        var warningArray = FindArray(root, "warnings");
        if (warningArray is null) return [];

        var result = new List<ExportWarning>();
        var orderedSubtitles = Subtitles.OrderBy(subtitle => subtitle.StartSeconds)
            .ThenBy(subtitle => subtitle.EndSeconds)
            .ToArray();
        foreach (var item in warningArray.Value.EnumerateArray())
        {
            var code = FindString(item, "code") ?? "";
            var message = FindString(item, "message") ?? "字幕需要复核。";
            var countValue = FindDouble(item, "count");
            var count = countValue is >= 0 and <= int.MaxValue ? (int)countValue.Value : (int?)null;
            if (code.Equals("subtitle_outside_kept_ranges", StringComparison.OrdinalIgnoreCase))
            {
                var omitted = orderedSubtitles
                    .Select((subtitle, index) => (subtitle, index))
                    .Where(entry => !Keeps.Any(keep => keep.StartSeconds < entry.subtitle.EndSeconds
                                                     && entry.subtitle.StartSeconds < keep.EndSeconds))
                    .Take(count ?? orderedSubtitles.Length)
                    .ToArray();
                if (omitted.Length > 0)
                {
                    foreach (var (subtitle, index) in omitted)
                    {
                        result.Add(new ExportWarning(
                            code,
                            index + 1,
                            subtitle.StartSeconds,
                            subtitle.EndSeconds,
                            count,
                            message));
                    }
                    continue;
                }
            }

            var cueIndexValue = FindDouble(item, "cueIndex");
            var cueIndex = cueIndexValue is >= 1 and <= int.MaxValue ? (int)cueIndexValue.Value : (int?)null;
            result.Add(new ExportWarning(
                code,
                cueIndex,
                FindDouble(item, "startSeconds"),
                FindDouble(item, "endSeconds"),
                count,
                message));
        }
        return result.ToArray();
    }

    private static string FormatExportWarning(ExportWarning warning)
    {
        if (warning.CueIndex is { } cueIndex
            && warning.StartSeconds is { } startSeconds
            && warning.EndSeconds is { } endSeconds)
        {
            return $"字幕第 {cueIndex} 行（源时间 {startSeconds:F2}–{endSeconds:F2} 秒）：{warning.Message}";
        }
        if (warning.Count is { } count)
            return $"字幕（{count} 行）：{warning.Message}";
        return warning.Message;
    }

    private void FocusSubtitleWarning(ExportWarning warning)
    {
        if (warning.CueIndex is not { } cueIndex || cueIndex < 1 || cueIndex > Subtitles.Count)
            return;
        var subtitle = Subtitles[cueIndex - 1];
        SubtitleGrid.SelectedItem = subtitle;
        SubtitleGrid.CurrentCell = new DataGridCellInfo(subtitle, SubtitleGrid.Columns[0]);
        SubtitleGrid.ScrollIntoView(subtitle);
        SubtitleGrid.Focus();
        Keyboard.Focus(SubtitleGrid);
    }

    private static JsonDocument? ParseLastJson(CliResult result)
    {
        if (result.LastJsonLine is not { } json) return null;
        try { return JsonDocument.Parse(json); }
        catch (JsonException) { return null; }
    }

    private static bool ReadOk(JsonElement root)
    {
        if (TryGetProperty(root, "ok", out var ok) && ok.ValueKind is JsonValueKind.True or JsonValueKind.False)
            return ok.GetBoolean();
        return true;
    }

    private static bool FindToolAvailable(JsonElement root, string name)
    {
        if (root.ValueKind == JsonValueKind.Object)
        {
            foreach (var property in root.EnumerateObject())
            {
                if (property.Name.Equals(name, StringComparison.OrdinalIgnoreCase))
                {
                    if (property.Value.ValueKind is JsonValueKind.True or JsonValueKind.False) return property.Value.GetBoolean();
                    if (property.Value.ValueKind == JsonValueKind.String) return !string.IsNullOrWhiteSpace(property.Value.GetString());
                    if (property.Value.ValueKind == JsonValueKind.Object)
                    {
                        var available = FindBoolean(property.Value, "available", "found", "present", "ok", "canRun");
                        if (available.HasValue) return available.Value;
                        return !string.IsNullOrWhiteSpace(FindString(property.Value, "path", "executable", "resolvedPath"));
                    }
                }
                if (property.Value.ValueKind is JsonValueKind.Object or JsonValueKind.Array)
                {
                    var nested = FindToolAvailable(property.Value, name);
                    if (nested) return true;
                }
            }
        }
        else if (root.ValueKind == JsonValueKind.Array)
        {
            foreach (var element in root.EnumerateArray())
                if (FindToolAvailable(element, name)) return true;
        }
        return false;
    }

    private static string ResolveToolLabel(JsonElement root, string name)
    {
        var tool = FindPropertyByName(root, name);
        if (tool is { } value)
            return value.ValueKind == JsonValueKind.String ? value.GetString() ?? "已检测" : FindString(value, "path", "executable", "resolvedPath", "version") ?? "已检测";
        return "已检测";
    }

    private static JsonElement? FindPropertyByName(JsonElement root, string name)
    {
        if (root.ValueKind == JsonValueKind.Object)
        {
            foreach (var property in root.EnumerateObject())
            {
                if (property.Name.Equals(name, StringComparison.OrdinalIgnoreCase)) return property.Value;
                var nested = FindPropertyByName(property.Value, name);
                if (nested is not null) return nested;
            }
        }
        else if (root.ValueKind == JsonValueKind.Array)
        {
            foreach (var element in root.EnumerateArray())
            {
                var nested = FindPropertyByName(element, name);
                if (nested is not null) return nested;
            }
        }
        return null;
    }

    private static bool? FindBoolean(JsonElement root, params string[] names)
    {
        foreach (var name in names)
            if (TryGetProperty(root, name, out var value) && value.ValueKind is JsonValueKind.True or JsonValueKind.False)
                return value.GetBoolean();
        return null;
    }

    private static JsonElement? FindObject(JsonElement root, params string[] names)
    {
        foreach (var name in names)
            if (TryGetProperty(root, name, out var value) && value.ValueKind == JsonValueKind.Object) return value;
        return null;
    }

    private static JsonElement? FindArray(JsonElement root, params string[] names)
    {
        foreach (var name in names)
            if (TryGetProperty(root, name, out var value) && value.ValueKind == JsonValueKind.Array) return value;
        return null;
    }

    private static string? FindString(JsonElement root, params string[] names)
    {
        foreach (var name in names)
        {
            if (!TryGetProperty(root, name, out var value)) continue;
            if (value.ValueKind == JsonValueKind.String) return value.GetString();
            if (value.ValueKind is JsonValueKind.Number or JsonValueKind.True or JsonValueKind.False) return value.ToString();
        }
        return null;
    }

    private static double? FindDouble(JsonElement root, params string[] names)
    {
        foreach (var name in names)
        {
            if (!TryGetProperty(root, name, out var value)) continue;
            if (value.ValueKind == JsonValueKind.Number && value.TryGetDouble(out var number)) return number;
            if (value.ValueKind == JsonValueKind.String && double.TryParse(value.GetString(), System.Globalization.NumberStyles.Float,
                    System.Globalization.CultureInfo.InvariantCulture, out number)) return number;
        }
        return null;
    }

    private static bool TryGetProperty(JsonElement root, string name, out JsonElement value)
    {
        if (root.ValueKind == JsonValueKind.Object)
        {
            foreach (var property in root.EnumerateObject())
            {
                if (property.Name.Equals(name, StringComparison.OrdinalIgnoreCase))
                {
                    value = property.Value;
                    return true;
                }
            }
        }
        value = default;
        return false;
    }

    private static string BuildMediaInfo(JsonElement media, double duration)
    {
        var videoTracks = ReadTrackLabels(media, audio: false);
        var resolution = videoTracks.FirstOrDefault() ?? "未检测到视频流";
        var audioCount = FindArray(media, "audio", "audioStreams", "audio_streams", "audios")?.GetArrayLength() ?? 0;
        return $"时长  {FormatDuration(duration)}\n画面  {resolution}\n音轨  {audioCount} 条";
    }

    private static List<string> ReadTrackLabels(JsonElement media, bool audio)
    {
        var aliases = audio
            ? new[] { "audio", "audioStreams", "audio_streams", "audios" }
            : new[] { "video", "videoStreams", "video_streams", "videos" };
        var array = FindArray(media, aliases);
        if (array is null && TryGetProperty(media, "streams", out var streams) && streams.ValueKind == JsonValueKind.Array)
            array = streams;
        var labels = new List<string>();
        if (array is null) return labels;

        var index = 0;
        foreach (var track in array.Value.EnumerateArray())
        {
            var type = FindString(track, "codec_type", "type");
            if (type is not null && !type.Equals(audio ? "audio" : "video", StringComparison.OrdinalIgnoreCase)) continue;
            var codec = FindString(track, "codecName", "codec_name", "codec") ?? "未知编码";
            var trackIndex = FindString(track, "index", "trackIndex") ?? index.ToString();
            if (audio)
            {
                var channels = FindString(track, "channels", "channelCount") ?? "?";
                var sampleRate = FindString(track, "sampleRate", "sample_rate");
                var channelDescription = channels == "1" ? "单声道" : channels == "2" ? "立体声" : $"{channels} 声道";
                labels.Add($"A{index + 1}  ·  {codec}  ·  {channelDescription}" + (sampleRate is null ? "" : $"  ·  {sampleRate} Hz"));
            }
            else
            {
                var width = FindString(track, "width") ?? "?";
                var height = FindString(track, "height") ?? "?";
                labels.Add($"{width} × {height}  ·  {codec}");
            }
            index++;
        }
        return labels;
    }

    private static List<AudioTrackDraft> ReadAudioTracks(JsonElement media)
    {
        var array = FindArray(media, "audio", "audioStreams", "audio_streams", "audios");
        if (array is null && TryGetProperty(media, "streams", out var streams) && streams.ValueKind == JsonValueKind.Array)
            array = streams;

        var tracks = new List<AudioTrackDraft>();
        if (array is null) return tracks;

        foreach (var item in array.Value.EnumerateArray())
        {
            var type = FindString(item, "codec_type", "type");
            if (type is not null && !type.Equals("audio", StringComparison.OrdinalIgnoreCase)) continue;

            var indexText = FindString(item, "index", "streamIndex", "trackIndex");
            if (!uint.TryParse(indexText, System.Globalization.NumberStyles.None,
                    System.Globalization.CultureInfo.InvariantCulture, out var streamIndex))
                continue;

            var channels = FindString(item, "channels", "channelCount");
            var channelDescription = channels switch
            {
                "1" => "单声道",
                "2" => "立体声",
                null => "声道未知",
                _ => $"{channels} 声道",
            };
            var codec = FindString(item, "codecName", "codec_name", "codec") ?? "编码未知";
            var sampleRate = FindString(item, "sampleRate", "sample_rate");
            var title = FindString(item, "title");
            tracks.Add(new AudioTrackDraft(
                streamIndex,
                tracks.Count + 1,
                codec,
                channelDescription,
                sampleRate,
                title,
                isAnalysisSelected: tracks.Count == 0));
        }

        return tracks;
    }

    private static OpenFileDialog NewExecutableDialog(string title, string fileName) => new()
    {
        Title = title,
        Filter = "Windows 可执行文件|*.exe|所有文件|*.*",
        CheckFileExists = true,
        Multiselect = false,
        FileName = fileName,
    };

    private async Task PersistToolSettingsAsync()
    {
        try
        {
            var result = await RunCliAsync(
                ["set-tools", "--ffmpeg", FfmpegPathBox.Text.Trim(), "--ffprobe", FfprobePathBox.Text.Trim(), "--json"],
                CancellationToken.None);
            using var document = ParseLastJson(result);
            if (result.ExitCode != 0 || document is null || !ReadOk(document.RootElement))
            {
                ShowCliFailure("无法保存媒体工具路径", result, document);
                return;
            }
            SetStatus("媒体工具路径已保存到 SQLite 用户状态库");
            await RefreshDiagnosticsAsync(restoreConfiguredPaths: true);
        }
        catch (Exception ex)
        {
            ShowError("无法保存媒体工具路径", ex.Message);
        }
    }

    private static string? FindConfiguredToolPath(JsonElement root, string toolName)
    {
        var capabilities = FindPropertyByName(root, "capabilities");
        if (capabilities is null) return null;
        var tool = FindPropertyByName(capabilities.Value, toolName);
        return tool is null ? null : FindString(tool.Value, "configuredPath", "configured_path");
    }

    private void SetStatus(string message)
    {
        if (_isClosing) return;
        BottomStatusText.Text = message;
    }

    private void ShowError(string title, string message)
    {
        if (_isClosing) return;
        MessageBox.Show(this, message, title, MessageBoxButton.OK, MessageBoxImage.Warning);
    }

    private bool TryGetCli(out string cliPath)
    {
        var configured = Environment.GetEnvironmentVariable("SMARTCUT_CLI");
        if (!string.IsNullOrWhiteSpace(configured) && File.Exists(configured))
        {
            cliPath = configured;
            return true;
        }

        var adjacent = Path.Combine(AppContext.BaseDirectory, "smartcut-cli.exe");
        if (File.Exists(adjacent))
        {
            cliPath = adjacent;
            return true;
        }

        var directory = new DirectoryInfo(AppContext.BaseDirectory);
        while (directory is not null)
        {
            foreach (var configuration in new[] { "debug", "release" })
            {
                var candidate = Path.Combine(directory.FullName, "target", configuration, "smartcut-cli.exe");
                if (File.Exists(candidate))
                {
                    cliPath = candidate;
                    return true;
                }
            }
            directory = directory.Parent;
        }
        cliPath = Path.Combine(AppContext.BaseDirectory, "smartcut-cli.exe");
        return false;
    }

    private static string FormatDuration(double seconds)
    {
        if (!double.IsFinite(seconds) || seconds < 0) return "--:--";
        var duration = TimeSpan.FromSeconds(seconds);
        return duration.TotalHours >= 1 ? duration.ToString(@"h\:mm\:ss") : duration.ToString(@"m\:ss");
    }

    private static string FormatClock(double seconds)
    {
        if (!double.IsFinite(seconds) || seconds < 0) seconds = 0;
        var duration = TimeSpan.FromSeconds(seconds);
        return duration.TotalHours >= 1 ? duration.ToString(@"h\:mm\:ss") : duration.ToString(@"m\:ss");
    }

    private static JsonElement? GetArrayOrNull(JsonElement root, params string[] names) => FindArray(root, names);

    private void HandleKeepGrid_Refresh(object? sender, EventArgs e) => RefreshKeepSummary();

    private sealed record PlanDto(
        int SchemaVersion,
        string? JobId,
        string SourcePath,
        double DurationSeconds,
        string OutputPath,
        string SrtPath,
        IReadOnlyList<KeepDto> Keep,
        IReadOnlyList<SubtitleDto> Subtitles,
        IReadOnlyList<uint>? OutputAudioStreamIndices,
        uint? AnalysisAudioStreamIndex = null,
        IReadOnlyList<KeepDto>? Locked = null,
        ulong Revision = 0,
        ContinuousClock? ContinuousAudio = null,
        CutReview? CutReview = null);
    private sealed record KeepDto(double StartSeconds, double EndSeconds);
    private sealed record SubtitleDto(double StartSeconds, double EndSeconds, string Text, TimedWord[]? Words = null);
    private sealed record ExportWarning(
        string Code,
        int? CueIndex,
        double? StartSeconds,
        double? EndSeconds,
        int? Count,
        string Message);
}
