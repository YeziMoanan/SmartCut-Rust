using System.IO;
using System.Text.Json;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using Microsoft.Win32;

namespace SmartCut.Desktop.Views;

public partial class ExportQueueSheet : UserControl
{
    internal Func<List<string>, Action<string>?, Task<JsonElement>> Invoke { get; set; } = null!;
    internal Func<Task<string>> Freeze { get; set; } = null!;
    private bool _running, _adding;
    public bool IsWorking => _running || _adding;
    private static readonly JsonSerializerOptions Options = new(JsonSerializerDefaults.Web);
    public ExportQueueSheet() => InitializeComponent();

    public async Task ShowAsync()
    {
        Visibility = Visibility.Visible;
        RunButton.Focus();
        await Guard(RefreshAsync);
    }
    private async Task Guard(Func<Task> action)
    {
        try { await action(); } catch (Exception ex) { Status.Text = ex.Message; }
    }
    private async Task RefreshAsync()
    {
        var selected = (Rows.SelectedItem as QueueItem)?.Id;
        var result = await Invoke(["queue", "--action", "list"], null);
        var items = result.GetProperty("items").Deserialize<List<QueueItem>>(Options) ?? [];
        Rows.ItemsSource = items;
        Rows.SelectedItem = items.FirstOrDefault(x => x.Id == selected);
        if (!IsWorking) Status.Text = $"共 {items.Count} 项。已加入的剪辑保存当时的区间、字幕和音轨。";
    }
    private async void Refresh_Click(object sender, RoutedEventArgs e) => await Guard(RefreshAsync);
    private async void AddDraft_Click(object sender, RoutedEventArgs e) => await Guard(async () =>
    {
        if (_adding) return;
        _adding = true;
        try
        {
            var snapshot = await Freeze();
            try { await Invoke(["queue","--action","add","--plan",snapshot],null); }
            finally { File.Delete(snapshot); }
        }
        finally { _adding = false; }
        await RefreshAsync();
    });
    private async void AddSources_Click(object sender, RoutedEventArgs e) => await Guard(async () =>
    {
        if (_adding) return;
        var picker = new OpenFileDialog { Multiselect = true, Title = "选择整段导出的视频", Filter = "视频|*.mp4;*.mkv;*.mov;*.avi;*.webm;*.m4v;*.ts;*.mts|所有文件|*.*" };
        if (picker.ShowDialog(Window.GetWindow(this)) != true) return;
        var folder = new OpenFolderDialog { Title = "选择批量输出目录" };
        if (folder.ShowDialog(Window.GetWindow(this)) != true) return;
        _adding = true;
        int added = 0;
        var errors = new List<string>();
        try
        {
            foreach (var path in picker.FileNames)
            {
                var output = Path.Combine(folder.FolderName, Path.GetFileNameWithoutExtension(path) + "-剪辑.mp4");
                try { await Invoke(["queue","--action","add-source","--input",path,"--output",output],null); added++; }
                catch (Exception ex) { errors.Add($"{Path.GetFileName(path)}：{ex.Message}"); }
            }
        }
        finally { _adding = false; }
        await RefreshAsync();
        Status.Text = $"加入 {added} 个任务。" + string.Join("；", errors);
    });
    private async void Run_Click(object sender, RoutedEventArgs e) => await Guard(async () =>
    {
        if (_running) return;
        _running = true;
        RunButton.IsEnabled = false;
        var timer = new System.Windows.Threading.DispatcherTimer { Interval = TimeSpan.FromSeconds(2) };
        var refreshing = false;
        timer.Tick += async (_,_) => {
            if (refreshing || Visibility != Visibility.Visible) return;
            refreshing = true;
            try { await Guard(RefreshAsync); } finally { refreshing = false; }
        };
        timer.Start();
        try
        {
            var result = await Invoke(["queue","--action","run"], line => {
                try {
                    using var parsed = JsonDocument.Parse(line);
                    if (parsed.RootElement.TryGetProperty("message",out var message)) Status.Text = message.GetString();
                } catch (JsonException) { }
            });
            await RefreshAsync();
            Status.Text = $"已处理 {result.GetProperty("processed")} 项，失败或取消 {result.GetProperty("unsuccessful")} 项。";
        }
        finally { timer.Stop(); _running = false; RunButton.IsEnabled = true; }
    });
    private async void Adjust_Click(object sender,RoutedEventArgs e) => await Guard(async () => {
        if (Rows.SelectedItem is not QueueItem item) { Status.Text = "先选择一项任务。"; return; }
        await Invoke(["queue","--action",(string)((Button)sender).Tag,"--id",item.Id],null);
        await RefreshAsync();
    });
    private void Close_Click(object sender,RoutedEventArgs e) => Visibility = Visibility.Collapsed;
    private void Sheet_KeyDown(object sender,KeyEventArgs e)
    {
        if (e.Key == Key.Escape) { Visibility = Visibility.Collapsed; e.Handled = true; }
    }
}

public sealed record QueueItem(string Id,string Source,string Output,string Status,string Detail)
{
    public string SourceName => Path.GetFileName(Source);
    public string StatusLabel => Status switch {
        "queued"=>"等待中","running"=>"正在导出","cancelling"=>"正在取消","cancelled"=>"已取消",
        "completed"=>"已交付","completed_with_warnings"=>"有提示","interrupted"=>"已中断","failed"=>"失败",_=>Status };
}

