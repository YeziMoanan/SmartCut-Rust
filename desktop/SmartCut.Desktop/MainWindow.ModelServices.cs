using System.IO;
using System.Text.Json;
using System.Windows;
using System.Windows.Controls;
using SmartCut.Desktop.Services;
using SmartCut.Desktop.Views;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private readonly ModelProfiles _modelProfiles = new();

    private void InitializeModelServices()
    {
        try { _modelProfiles.Reload(); }
        catch (Exception ex) { CandidateCard.CandidateStatus.Text = $"无法读取模型服务配置。{LimitText(ex.Message, 160)}"; }
        SelectRankMode(_modelProfiles.SelectedMode);
        CandidateCard.RankingMode.SelectionChanged += (_, _) =>
        {
            try { _modelProfiles.SelectMode(RankMode); }
            catch (Exception ex) { CandidateCard.CandidateStatus.Text = $"无法记住本次排序方式。{LimitText(ex.Message, 120)}"; }
        };
        CandidateCard.ManageServices.Click += (_, _) =>
        {
            try
            {
                _modelProfiles.Reload();
                var dialog = new ModelServicesWindow(_modelProfiles, CallModelServiceAsync) { Owner = this };
                dialog.ShowDialog();
                if (dialog.Used)
                {
                    _rankCache = null;
                    SelectRankMode("service");
                }
                ConfigureRanking();
            }
            catch (Exception ex) { CandidateCard.CandidateStatus.Text = LimitText(ex.Message, 200); }
        };
    }

    private void SelectRankMode(string mode) =>
        CandidateCard.RankingMode.SelectedItem = CandidateCard.RankingMode.Items.OfType<ComboBoxItem>().First(i => Equals(i.Tag, mode));

    internal async Task<string[]> CallModelServiceAsync(string action, ModelProfile profile, string key, CancellationToken token)
    {
        if (!TryGetCli(out var cli)) throw new FileNotFoundException("找不到 SmartCut 核心，请检查安装包。");
        var args = new List<string> { "model-service", "--action", action, "--provider", profile.Provider, "--endpoint", profile.Endpoint };
        if (!string.IsNullOrEmpty(profile.Model)) args.AddRange(["--model", profile.Model]);
        args.Add("--json");
        var result = await new CliClient(cli).RunAsync(args, null, null, token, key).ConfigureAwait(false);
        token.ThrowIfCancellationRequested();
        using var json = JsonDocument.Parse(result.LastJsonLine ?? throw new InvalidDataException("模型服务没有返回有效结果。"));
        var root = json.RootElement;
        if (result.ExitCode != 0 || !ReadOk(root))
        {
            var message = FindObject(root, "error") is { } error ? FindString(error, "message") : null;
            throw new InvalidDataException(LimitText(message ?? "模型服务请求失败，请检查地址、密钥和模型权限。", 240));
        }
        if (action == "test")
        {
            if (FindString(root, "model") != profile.Model) throw new InvalidDataException("试用返回的模型与请求不符。");
            return [];
        }
        return root.GetProperty("models").EnumerateArray().Select(x => x.GetString()!).ToArray();
    }
}
