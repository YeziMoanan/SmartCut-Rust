namespace SmartCut.Desktop.Models;

public sealed class JobItem
{
    public string Id { get; init; } = string.Empty;
    public string Title { get; init; } = "未命名任务";
    public string Detail { get; init; } = string.Empty;
}
