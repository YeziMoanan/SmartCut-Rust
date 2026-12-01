using System.IO;
using System.Security.Cryptography;
using System.Windows;
using System.Windows.Controls;
using SmartCut.Desktop.Services;

namespace SmartCut.Desktop.Views;

public partial class ModelServicesWindow : Window
{
    private readonly ModelProfiles _profiles;
    private readonly Func<string, ModelProfile, string, CancellationToken, Task<string[]>> _request;
    private Guid _editing;
    private bool _loading;
    private CancellationTokenSource? _operation;
    internal bool Used { get; private set; }

    internal ModelServicesWindow(ModelProfiles profiles,
        Func<string, ModelProfile, string, CancellationToken, Task<string[]>> request)
    {
        InitializeComponent();
        _profiles = profiles;
        _request = request;
        Preset.ItemsSource = ModelPreset.All;
        Preset.SelectionChanged += (_, _) =>
        {
            if (_loading || Preset.SelectedItem is not ModelPreset preset) return;
            ChangeDestination();
            ProfileName.Text = preset.Name;
            Endpoint.Text = preset.Endpoint;
            Model.Text = "";
        };
        Profiles.SelectionChanged += (_, _) =>
        {
            if (!_loading && Profiles.SelectedItem is ModelProfile entry) Edit(entry);
        };
        Endpoint.TextChanged += (_, _) => { if (!_loading) ChangeDestination(); };
        AddProfile.Click += (_, _) => Edit(null);
        DeleteProfile.Click += (_, _) => Remove();
        UseProfile.Click += (_, _) => Save();
        ListModels.Click += async (_, _) => await QueryAsync("list");
        TestModel.Click += async (_, _) => await QueryAsync("test");
        CancelRequest.Click += (_, _) => _operation?.Cancel();
        Closed += (_, _) => { _operation?.Cancel(); ApiKey.Clear(); };
        Profiles.ItemsSource = _profiles.Items;
        Edit(_profiles.Active ?? _profiles.Items.FirstOrDefault());
    }

    private void ChangeDestination()
    {
        _operation?.Cancel();
        ApiKey.Clear();
        RememberKey.IsChecked = false;
        string model = Model.Text;
        Model.ItemsSource = null;
        Model.Text = model;
        Status.Text = "";
    }

    private void Edit(ModelProfile? entry)
    {
        _loading = true;
        try
        {
            var preset = entry is null ? ModelPreset.All[0] : ModelPreset.All.First(p => p.Id == entry.Provider);
            _editing = entry?.Id ?? Guid.NewGuid();
            Profiles.SelectedItem = entry;
            Preset.SelectedItem = preset;
            ProfileName.Text = entry?.Name ?? preset.Name;
            Endpoint.Text = entry?.Endpoint ?? preset.Endpoint;
            Model.ItemsSource = null;
            Model.Text = entry?.Model ?? "";
            ApiKey.Clear();
            RememberKey.IsChecked = entry?.SealedKey is { Length: > 0 };
            Status.Text = "";
            if (entry != null)
            {
                try { ApiKey.Password = _profiles.KeyFor(entry); }
                catch (Exception ex) when (ex is CryptographicException or FormatException)
                { Status.Text = "Windows 无法解密已保存的密钥，请重新填写后保存。"; }
            }
            DeleteProfile.IsEnabled = entry != null;
        }
        finally { _loading = false; }
    }

    private ModelProfile ReadEditor(bool requireModel)
    {
        var preset = (ModelPreset)Preset.SelectedItem;
        var profile = new ModelProfile(_editing, ProfileName.Text.Trim(), preset.Id, Endpoint.Text.Trim(), Model.Text.Trim());
        profile.Validate(requireModel);
        return profile;
    }

    private async Task QueryAsync(string action)
    {
        if (_operation != null) return;
        using var session = new CancellationTokenSource(TimeSpan.FromSeconds(90));
        _operation = session;
        try
        {
            var profile = ReadEditor(action == "test");
            SetBusy(true);
            Status.Text = action == "list" ? "正在获取可用模型…" : "正在检查示例排序…";
            var models = await _request(action, profile, ApiKey.Password, session.Token);
            session.Token.ThrowIfCancellationRequested();
            if (action == "list")
            {
                Model.ItemsSource = models;
                // Keep an explicitly entered deployment ID even if discovery omits it.
                Model.Text = profile.Model.Length == 0 ? models.FirstOrDefault() ?? "" : profile.Model;
                Status.Text = models.Length == 0 ? "没有返回模型。可以手动填写模型 ID。" : $"已获取 {models.Length} 个模型。";
            }
            else Status.Text = $"模型 {profile.Model} 已完成示例排序。";
        }
        catch (OperationCanceledException) { Status.Text = "请求已取消或超时，可以重试。"; }
        catch (Exception ex)
        {
            Status.Text = ex.Message + (action == "list" ? " 也可手动填写模型 ID。" : "");
        }
        finally { _operation = null; SetBusy(false); }
    }

    private void SetBusy(bool busy)
    {
        Profiles.IsEnabled = AddProfile.IsEnabled = Preset.IsEnabled = ProfileName.IsEnabled = Endpoint.IsEnabled =
            ApiKey.IsEnabled = RememberKey.IsEnabled = Model.IsEnabled = ListModels.IsEnabled =
            TestModel.IsEnabled = UseProfile.IsEnabled = !busy;
        DeleteProfile.IsEnabled = !busy && _profiles.Items.Any(p => p.Id == _editing);
        CancelRequest.Visibility = busy ? Visibility.Visible : Visibility.Collapsed;
    }

    private void Save()
    {
        try
        {
            var profile = ReadEditor(true);
            _profiles.Save(profile, ApiKey.Password, RememberKey.IsChecked == true);
            Used = true;
            Close();
        }
        catch (Exception ex) { Status.Text = ex.Message; }
    }

    private void Remove()
    {
        try
        {
            _profiles.Remove(_editing);
            _loading = true;
            Profiles.ItemsSource = _profiles.Items;
            _loading = false;
            Edit(_profiles.Active ?? _profiles.Items.FirstOrDefault());
            Status.Text = "已移除此配置及其密钥。";
        }
        catch (Exception ex) { Status.Text = ex.Message; }
    }
}
