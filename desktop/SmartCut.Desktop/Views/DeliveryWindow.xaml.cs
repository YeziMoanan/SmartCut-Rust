using System.ComponentModel;
using System.Globalization;
using System.IO;
using System.Windows;
using Microsoft.Win32;

namespace SmartCut.Desktop.Views;

public partial class DeliveryWindow : Window
{
    private readonly string _job;
    private readonly Func<string[], CancellationToken, Task> _run;
    private string? _music;
    private CancellationTokenSource? _running;

    public DeliveryWindow(string job, Func<string[], CancellationToken, Task> run)
    {
        InitializeComponent();
        _job = job;
        _run = run;
    }

    private void Music_Click(object sender, RoutedEventArgs e)
    {
        var picker = new OpenFileDialog { Title = "选择配乐", Filter = "音频|*.wav;*.mp3;*.aac;*.m4a;*.flac;*.ogg|所有文件|*.*" };
        if (picker.ShowDialog(this) != true) return;
        Library.Visibility = Visibility.Collapsed;
        Library.SelectedIndex = -1;
        _music = picker.FileName;
        MusicName.Text = Path.GetFileName(_music);
        MusicName.ToolTip = _music;
    }

    private async void Library_Click(object sender, RoutedEventArgs e)
    {
        var folder = new OpenFolderDialog { Title = "选择本地配乐目录" };
        if (folder.ShowDialog(this) != true) return;
        Options.IsEnabled = false;
        Generate.IsEnabled = false;
        try
        {
            var types = new HashSet<string>(StringComparer.OrdinalIgnoreCase) { ".wav", ".mp3", ".aac", ".m4a", ".flac", ".ogg" };
            var files = await Task.Run(() => new DirectoryInfo(folder.FolderName).EnumerateFiles()
                .Where(f => types.Contains(f.Extension)).OrderBy(f => f.Name, StringComparer.CurrentCultureIgnoreCase).ToArray());
            ClearMusic_Click(sender, e);
            Library.ItemsSource = files;
            if (files.Length > 0)
            {
                Library.Visibility = Visibility.Visible;
                Library.SelectedIndex = 0;
            }
            Status.Text = files.Length == 0 ? "此目录没有支持的配乐文件。" : $"已读取 {files.Length} 首曲目。";
        }
        catch (Exception ex) { Status.Text = ex.Message; }
        finally { Options.IsEnabled = Generate.IsEnabled = true; }
    }

    private void Library_Changed(object sender, System.Windows.Controls.SelectionChangedEventArgs e)
    {
        if (Library.SelectedItem is not FileInfo song) return;
        _music = song.FullName;
        MusicName.Text = song.Name;
        MusicName.ToolTip = _music;
    }

    private void ClearMusic_Click(object sender, RoutedEventArgs e)
    {
        _music = null;
        Library.SelectedIndex = -1;
        Library.Visibility = Visibility.Collapsed;
        MusicName.Text = "未选择配乐";
        MusicName.ToolTip = null;
    }

    private void Window_Closing(object? sender, CancelEventArgs e)
    {
        if (_running == null) return;
        e.Cancel = true;
        _running.Cancel();
        Status.Text = "正在取消交付…";
    }

    private void Close_Click(object sender, RoutedEventArgs e) => Close();

    private async void Generate_Click(object sender, RoutedEventArgs e)
    {
        if (Stems.IsChecked != true && Burn.IsChecked != true && Fade.IsChecked != true && Normalize.IsChecked != true && _music == null)
        {
            Status.Text = "请选择一种输出或添加配乐。";
            return;
        }
        var picker = new OpenFolderDialog { Title = "选择新交付包的父目录" };
        if (picker.ShowDialog(this) != true) return;
        string dir = Path.Combine(picker.FolderName, $"SmartCut-交付-{DateTime.Now:yyyyMMdd-HHmmss-fff}");
        var args = new List<string> { "delivery", "--id", _job, "--directory", dir,
            "--stems", Stems.IsChecked == true ? "true" : "false",
            "--burn", Burn.IsChecked == true ? "true" : "false",
            "--fade", Fade.IsChecked == true ? "true" : "false",
            "--normalize", Normalize.IsChecked == true ? "true" : "false" };
        if (_music != null) args.AddRange(["--bgm", _music, "--bgm-db", Gain.Value.ToString("0", CultureInfo.InvariantCulture)]);
        using var cancel = new CancellationTokenSource();
        _running = cancel;
        Options.IsEnabled = Generate.IsEnabled = false;
        CloseButton.Content = "取消交付";
        Status.Text = "正在校验已交付文件并生成新版本…";
        try { await _run(args.ToArray(), cancel.Token); Status.Text = $"已生成交付包：{dir}"; }
        catch (OperationCanceledException) { Status.Text = "已取消交付。"; }
        catch (Exception ex) { Status.Text = ex.Message; }
        finally
        {
            _running = null;
            Options.IsEnabled = Generate.IsEnabled = true;
            CloseButton.Content = "关闭";
        }
    }
}
