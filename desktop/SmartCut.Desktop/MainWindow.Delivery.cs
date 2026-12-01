using System.Windows;
using SmartCut.Desktop.Views;

namespace SmartCut.Desktop;

public partial class MainWindow
{
    private void Delivery_Click(object sender, RoutedEventArgs e)
    {
        if (string.IsNullOrWhiteSpace(_jobId))
        {
            SetStatus("请先导出 MP4，或从最近任务中恢复已交付的剪辑。");
            return;
        }
        new DeliveryWindow(_jobId, RunDeliveryAsync) { Owner = this }.ShowDialog();
    }

    private async Task RunDeliveryAsync(string[] arguments, CancellationToken cancellationToken)
    {
        var result = await RunCliAsync(WithToolPaths([.. arguments]), cancellationToken);
        using var response = System.Text.Json.JsonDocument.Parse(result.LastJsonLine ?? "{}");
        if (result.ExitCode != 0 || !response.RootElement.TryGetProperty("ok", out var ok) || !ok.GetBoolean())
            throw new InvalidOperationException(response.RootElement.TryGetProperty("error", out var error)
                ? error.GetProperty("message").GetString() : "交付未完成。");
    }
}
