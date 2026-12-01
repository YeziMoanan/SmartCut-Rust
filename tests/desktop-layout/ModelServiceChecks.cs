using System.IO;
using System.Security.Cryptography;
using System.Windows;
using System.Windows.Controls;
using SmartCut.Desktop;
using SmartCut.Desktop.Services;
using SmartCut.Desktop.Views;

static class ModelServiceChecks
{
    internal static void Check()
    {
        const string key = "only-for-offscreen-4381";
        var profiles = new ModelProfiles();
        var one = new ModelProfile(Guid.NewGuid(), "一号", "deepseek", "https://api.deepseek.com", "test-model");
        profiles.Save(one, key, true);
        Check(profiles.KeyFor(profiles.Active!) == key, "missing session key");
        var reopened = new ModelProfiles();
        reopened.Reload();
        Check(reopened.Active?.Id == one.Id && reopened.KeyFor(reopened.Active) == key, "DPAPI key did not survive restart");
        var file = Path.Combine(Path.GetDirectoryName(Environment.GetEnvironmentVariable("SMARTCUT_DATABASE")!)!, "model-services.json");
        Check(!File.ReadAllText(file).Contains(key, StringComparison.Ordinal), "plaintext persisted");
        try
        {
            _ = reopened.KeyFor(reopened.Active! with { Endpoint = "https://example.org/v1" });
            throw new InvalidDataException("A changed endpoint received the saved key.");
        }
        catch (CryptographicException) { }

        var main = new MainWindow();
        var card = (FrameworkElement)main.FindName("CandidateCard");
        Check(((TextBlock)card.FindName("ActiveService")).Text.Contains("test-model"), "main window failed to restore model selection");
        var mode = (ComboBox)card.FindName("RankingMode");
        mode.SelectedItem = mode.Items.OfType<ComboBoxItem>().First(item => Equals(item.Tag, "local"));
        var resumed = new ModelProfiles();
        resumed.Reload();
        Check(resumed.SelectedMode == "local" && resumed.Active?.Id == one.Id, "local GGUF selection lost after using a service");
        var another = new ModelProfile(Guid.NewGuid(), "二号", "ollama", "http://127.0.0.1:11434/v1", "local-model");
        reopened.Save(another, "session-only", false);
        Check(!File.ReadAllText(file).Contains("session-only", StringComparison.Ordinal), "session key persisted");
        var fresh = new ModelProfiles();
        fresh.Reload();
        Check(fresh.Items.Length == 2 && fresh.KeyFor(fresh.Active!) == "", "session key survived restart");
        var calls = new List<string>();
        var dialog = new ModelServicesWindow(reopened, (action, profile, secret, token) =>
        {
            calls.Add(action);
            Check(secret == "" && profile.Endpoint == "http://127.0.0.1:1234/v1", "key crossed service boundary");
            return Task.FromResult(action == "list" ? new[] { "chat-local:1", "chat-local:2" } : Array.Empty<string>());
        });
        T Field<T>(string name) where T : FrameworkElement => (T)dialog.FindName(name);
        void Click(string name) => Field<Button>(name).RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
        var preset = Field<ComboBox>("Preset");
        var typed = Field<PasswordBox>("ApiKey");
        var model = Field<ComboBox>("Model");
        var status = Field<TextBlock>("Status");
        Check(typed.Password == "session-only", "saved profile switch lost its scoped key");
        Field<TextBox>("Endpoint").Text = "http://127.0.0.1:9001/v1";
        Check(typed.Password.Length == 0, "endpoint edit retained old key");
        preset.SelectedItem = ModelPreset.All.Single(x => x.Id == "lmstudio");
        Click("ListModels");
        Check(model.Items.Count == 2 && model.Text == "chat-local:1", "could not select discovered model");
        model.Text = "manual-deployment";
        Click("TestModel");
        Check(status.Text.Contains("manual-deployment") && calls.SequenceEqual(["list", "test"]), "manual deployment trial failed");
        typed.Password = "must-clear-on-switch";
        Field<ComboBox>("Profiles").SelectedItem = reopened.Items.Single(x => x.Id == one.Id);
        Check(typed.Password == key && model.Items.Count == 0, "profile switch retained another profile's results");
        Click("DeleteProfile");
        fresh.Reload();
        Check(fresh.Items.Length == 1 && fresh.Items[0].Id == another.Id, "profile removal changed the wrong service");
        Click("AddProfile");
        Field<TextBox>("ProfileName").Text = "保存后的配置";
        Field<ComboBox>("Model").Text = "new-deployment";
        Click("UseProfile");
        var restarted = new ModelProfiles();
        restarted.Reload();
        Check(dialog.Used && restarted.Active?.Name == "保存后的配置" && restarted.Active.Model == "new-deployment", "save did not select the new service");
    }

    // The local HTTP fixture in verify-model-service.py accepts only these synthetic values.
    internal static void CheckPipe(MainWindow main, string cli, string endpoint)
    {
        var uri = new Uri(endpoint);
        Check(uri.Host == "127.0.0.1", "expected a loopback fixture");
        cli = Path.GetFullPath(cli);
        Environment.SetEnvironmentVariable("SMARTCUT_CLI", cli);
        var profile = new ModelProfile(Guid.NewGuid(), "test", "openai", endpoint, "studio/team-chat:latest");
        const string key = "synthetic-service-key";
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));
        var models = main.CallModelServiceAsync("list", profile, key, timeout.Token).GetAwaiter().GetResult();
        Check(models.Contains(profile.Model), "discovered list missing the test deployment");
        main.CallModelServiceAsync("test", profile, key, timeout.Token).GetAwaiter().GetResult();
        string[] text = ["先检查电源。", "嗯，那个。", "测量之前必须把旋钮调到电压档。", "讲完了。"];
        CandidateSpan[] speech = text.Select((_, i) => new CandidateSpan(1000*i, 1000*(i+1))).ToArray();
        var ranking = new RankRequest(profile.Provider, "", profile.Model, endpoint, true, text.Select((s, i) => new RankSentence(i, s)).ToArray());
        var candidate = new SuggestionRequest(4000, 50, speech, [], [], ranking, false, null);
        var result = SuggestionClient.PreviewAsync(cli, candidate, "missing-python.exe", key, timeout.Token).GetAwaiter().GetResult();
        Check(result.Keep.SequenceEqual([speech[0], speech[2]]) && result.Ranking?.Reasons.Length == 4, "model ordering failed to reach the editor");
    }

    private static void Check(bool condition, string message)
    {
        if (!condition) throw new InvalidDataException(message);
    }
}
