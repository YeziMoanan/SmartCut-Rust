using System.IO;
using System.Net;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;

namespace SmartCut.Desktop.Services;

internal sealed record ModelPreset(string Id, string Name, string Endpoint)
{
    internal static readonly ModelPreset[] All = [
        new("deepseek", "DeepSeek", "https://api.deepseek.com"),
        new("glm", "智谱 GLM", "https://open.bigmodel.cn/api/paas/v4"),
        new("openai", "OpenAI Chat Completions", "https://api.openai.com/v1"),
        new("responses", "OpenAI Responses / 兼容服务", "https://api.openai.com/v1"),
        new("compatible", "自定义 Chat Completions 服务", ""),
        new("ollama", "本机 Ollama", "http://127.0.0.1:11434/v1"),
        new("lmstudio", "本机 LM Studio", "http://127.0.0.1:1234/v1"),
        new("claude", "Anthropic Claude", "https://api.anthropic.com/v1/messages"),
        new("gemini", "Google Gemini", "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"),
    ];

    internal static string Label(string id) => All.FirstOrDefault(p => p.Id == id)?.Name ?? id;
}

internal sealed record ModelProfile(Guid Id, string Name, string Provider, string Endpoint, string Model, string? SealedKey = null)
{
    internal void Validate(bool requireModel)
    {
        if (Id == Guid.Empty || string.IsNullOrWhiteSpace(Name) || Name.Length > 80 || Name.Any(char.IsControl))
            throw new InvalidDataException("请填写 1 至 80 字的配置名称。");
        if (!ModelPreset.All.Any(p => p.Id == Provider))
            throw new InvalidDataException("请选择支持的接口类型。");
        if (Endpoint.Length > 2048 || Endpoint.Contains('\\') || Endpoint.Any(char.IsWhiteSpace) ||
            !Uri.TryCreate(Endpoint.Replace("{model}", "model"), UriKind.Absolute, out var uri) ||
            string.IsNullOrEmpty(uri.Host) || uri.UserInfo.Length != 0 || uri.Query.Length != 0 || uri.Fragment.Length != 0)
            throw new InvalidDataException("请输入完整服务地址。API Key 请填入专用密钥栏。");
        var host = uri.IdnHost;
        bool loopback = host.Equals("localhost", StringComparison.OrdinalIgnoreCase) ||
            (IPAddress.TryParse(host.Trim('[', ']'), out var address) && IPAddress.IsLoopback(address));
        if (uri.Scheme != "https" && !(loopback && uri.Scheme == "http"))
            throw new InvalidDataException("远程服务需要 HTTPS 地址，本机回环服务也可使用 HTTP。");
        if (Provider is "ollama" or "lmstudio" && !loopback)
            throw new InvalidDataException("本机服务需要 localhost、127.0.0.1 或 [::1] 地址。");
        if ((requireModel && string.IsNullOrWhiteSpace(Model)) || Model.Length > 256 || Model.Any(char.IsControl))
            throw new InvalidDataException("请手动填写模型 ID，或先获取可用模型。");
    }

    // Bind material stored with DPAPI to this exact configuration and destination.
    internal byte[] Entropy => Encoding.UTF8.GetBytes($"SmartCut/model/v1\n{Id:D}\n{Provider}\n{Endpoint}");
}

internal sealed class ModelProfiles
{
    private sealed record Settings(int Version, Guid? Active, ModelProfile[] Profiles, string? RankMode = null);
    private readonly string _file;
    private readonly Dictionary<Guid, (string Provider, string Endpoint, string Key)> _sessionKeys = [];
    internal ModelProfile[] Items { get; private set; } = [];
    internal ModelProfile? Active { get; private set; }
    internal string SelectedMode { get; private set; } = "rule";

    internal ModelProfiles()
    {
        var folder = Environment.GetEnvironmentVariable("SMARTCUT_DATABASE") is { Length: > 0 } db
            ? Path.GetDirectoryName(Path.GetFullPath(db))!
            : Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "SmartCut-Rust");
        _file = Path.Combine(folder, "model-services.json");
    }

    internal void Reload()
    {
        if (!File.Exists(_file)) { Items = []; Active = null; SelectedMode = "rule"; return; }
        if (new FileInfo(_file).Length > 4 * 1024 * 1024) throw new InvalidDataException("模型服务配置超过大小限制。");
        var data = JsonSerializer.Deserialize<Settings>(File.ReadAllBytes(_file));
        if (data is not { Version: 1, Profiles.Length: <= 100 } ||
            data.Profiles.Any(p => p is null || p.Name is null || p.Endpoint is null || p.Model is null) ||
            data.Profiles.Select(p => p.Id).Distinct().Count() != data.Profiles.Length)
            throw new InvalidDataException("无法读取模型服务配置。");
        foreach (var profile in data.Profiles) profile.Validate(true);
        Apply(data);
    }

    private void Apply(Settings data)
    {
        Items = data.Profiles;
        Active = Items.FirstOrDefault(p => p.Id == data.Active);
        SelectedMode = data.RankMode switch
        {
            "local" or "rule" or "preference" => data.RankMode,
            _ when Active != null => "service",
            _ => "rule"
        };
    }

    internal string KeyFor(ModelProfile profile)
    {
        if (_sessionKeys.TryGetValue(profile.Id, out var item) &&
            item.Provider == profile.Provider && item.Endpoint == profile.Endpoint)
            return item.Key;
        return profile.SealedKey is { Length: > 0 } cipher ? TransformKey(profile, cipher, false) : "";
    }

    private static string TransformKey(ModelProfile profile, string input, bool encrypt)
    {
        byte[] source = encrypt ? Encoding.UTF8.GetBytes(input) : Convert.FromBase64String(input);
        byte[]? result = null;
        try
        {
            result = encrypt ? ProtectedData.Protect(source, profile.Entropy, DataProtectionScope.CurrentUser)
                : ProtectedData.Unprotect(source, profile.Entropy, DataProtectionScope.CurrentUser);
            return encrypt ? Convert.ToBase64String(result) : Encoding.UTF8.GetString(result);
        }
        finally
        {
            CryptographicOperations.ZeroMemory(source);
            if (result != null) CryptographicOperations.ZeroMemory(result);
        }
    }

    internal void Save(ModelProfile profile, string key, bool remember)
    {
        profile.Validate(true);
        if (key.Length > 4096 || key.Any(char.IsControl)) throw new InvalidDataException("API Key 中含有换行或超出长度限制。");
        var saved = profile with { SealedKey = remember && key.Length != 0 ? TransformKey(profile, key, true) : null };
        Change(() =>
        {
            if (Items.Length >= 100 && Items.All(x => x.Id != saved.Id)) throw new InvalidDataException("最多可保存 100 套配置。");
            var entries = Items.Where(p => p.Id != saved.Id).Append(saved).OrderBy(p => p.Name).ToArray();
            return new Settings(1, saved.Id, entries, "service");
        });
        _sessionKeys[saved.Id] = (saved.Provider, saved.Endpoint, key);
    }

    internal void Remove(Guid id)
    {
        Change(() => new Settings(1, Active?.Id == id ? null : Active?.Id, Items.Where(p => p.Id != id).ToArray(), SelectedMode));
        _sessionKeys.Remove(id);
    }

    internal void SelectMode(string mode)
    {
        if (mode == SelectedMode || mode == "service" && Active == null) return;
        Change(() => new Settings(1, Active?.Id, Items, mode));
    }

    private void Change(Func<Settings> update)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(_file)!);
        using var guard = new FileStream(_file + ".lock", FileMode.OpenOrCreate, FileAccess.Write, FileShare.None);
        Reload();
        var data = update();
        var temp = _file + "." + Guid.NewGuid().ToString("N") + ".tmp";
        try
        {
            File.WriteAllBytes(temp, JsonSerializer.SerializeToUtf8Bytes(data));
            File.Move(temp, _file, true);
        }
        finally { File.Delete(temp); }
        Apply(data);
    }
}
