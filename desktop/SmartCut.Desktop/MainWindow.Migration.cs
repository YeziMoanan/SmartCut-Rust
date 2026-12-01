using System.Text.Json;
using System.Windows;
using SmartCut.Desktop.Views;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private async Task<JsonElement> RunMigrationAsync(string[] args, CancellationToken token)
    {
        var result = await RunCliAsync(WithToolPaths(["legacy-migrate", .. args]), token);
        using var response = JsonDocument.Parse(result.LastJsonLine ?? "{}");
        var root = response.RootElement;
        if (result.ExitCode != 0 || !root.TryGetProperty("ok", out var ok) || !ok.GetBoolean())
            throw new InvalidOperationException(root.TryGetProperty("error", out var error)
                ? error.GetProperty("message").GetString() : "无法读取迁移结果。");
        return root.Clone();
    }

    private bool _restoredLegacyPreferences;

    private void ApplyLegacyPreferences(JsonElement prefs)
    {
        if (prefs.ValueKind != JsonValueKind.Object) return;
        _restoredLegacyPreferences = true;
        if (prefs.TryGetProperty("keepPercent", out var ratio)) CandidateCard.CandidatePercent.Value = ratio.GetInt32();
        if (prefs.TryGetProperty("gameMode", out var mode)) CandidateCard.GameMode.IsChecked = mode.GetBoolean();
        if (prefs.TryGetProperty("asrModelHint", out var model))
        {
            LegacyModelHint.Text = $"旧设置中的识别模型：{model.GetString()}";
            LegacyModelHint.Visibility = Visibility.Visible;
        }
    }

    private async void LegacyMigration_Click(object sender, RoutedEventArgs e)
    {
        var dialog = new MigrationWindow(RunMigrationAsync) { Owner = this };
        dialog.ShowDialog();
        if (dialog.ImportedSettings is { } preferences) ApplyLegacyPreferences(preferences);
        if (dialog.ImportedIndex)
        {
            await RefreshJobsAsync();
            SetStatus("旧索引已建为新草稿，在最近任务中双击检查字幕和音轨。");
        }
    }
}
