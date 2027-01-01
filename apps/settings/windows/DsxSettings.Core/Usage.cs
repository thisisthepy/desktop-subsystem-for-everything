using System.Collections.ObjectModel;
using System.Text.Json;

namespace Dsx.Settings.Core;

/// <summary>What a system takes of this computer now: its disk, and its memory while it runs. It is asked
/// for when a page that shows it opens, when the system starts or stops meanwhile, and when the user asks
/// again: nothing tells how much a running program takes at each change.</summary>
public sealed class Usage : Shown
{
    private readonly InstanceRow _owner;
    private readonly ITextSource _text;
    private string _state;
    private int _shown;
    private int _asked;

    internal Usage(InstanceRow owner, ITextSource text)
    {
        _owner = owner;
        _text = text;
        _state = owner.Value.State;
    }

    /// <summary>A desktop of the system that has files and programs of its own.</summary>
    public sealed record Part(string Name, string Disk, string Memory);

    public bool IsAsking { get; private set; }
    public bool CanAsk => !IsAsking;
    public string Disk { get; private set; } = "";

    /// <summary>It runs, and its memory is known.</summary>
    public bool HasMemory { get; private set; }
    public bool HasNoMemory { get; private set; }
    public string Memory { get; private set; } = "";
    public string PrivateMemory { get; private set; } = "";
    public string SharedMemory { get; private set; } = "";
    public string AnonymousMemory { get; private set; } = "";
    public string FileMemory { get; private set; } = "";

    public ObservableCollection<Part> Desktops { get; } = new();
    public bool HasDesktops => Desktops.Count > 0;

    /// <summary>A page that shows it opened or closed.</summary>
    public void Seen(bool seen)
    {
        _shown += seen ? 1 : -1;
        if (seen)
        {
            _ = AskAsync();
        }
    }

    /// <summary>The system's program said something of it.</summary>
    internal void Told()
    {
        var before = _state;
        _state = _owner.Value.State;
        if (_state != before && _shown > 0)
        {
            _ = AskAsync();
        }
    }

    public async Task AskAsync()
    {
        var asked = ++_asked;
        IsAsking = true;
        Changed();
        var (printed, why) = await _owner.Program.AskAsync("status", _owner.Value.Id, "--json");
        if (asked != _asked)
        {
            // It was asked again meanwhile, and that answer is the newer one.
            return;
        }
        IsAsking = false;
        try
        {
            if (why is null)
            {
                Read(printed);
            }
        }
        catch (Exception e) when (e is JsonException or KeyNotFoundException or InvalidOperationException)
        {
            why = e.Message;
        }
        if (why is not null)
        {
            _owner.Refuse(why);
        }
        Changed();
    }

    private void Read(string printed)
    {
        using var answer = JsonDocument.Parse(printed);
        var system = answer.RootElement.GetProperty("distributions").EnumerateArray().Single();
        Disk = FeatureRow.SizeText(system.GetProperty("disk_bytes").GetInt64());
        var memory = system.GetProperty("memory");
        HasMemory = memory.ValueKind == JsonValueKind.Object;
        HasNoMemory = !HasMemory;
        if (HasMemory)
        {
            Memory = Kib(memory, "private_kb", "shared_kb");
            PrivateMemory = Kib(memory, "private_kb");
            SharedMemory = Kib(memory, "shared_kb");
            AnonymousMemory = Kib(memory, "anonymous_kb");
            FileMemory = Kib(memory, "file_kb");
        }
        Desktops.Clear();
        foreach (var desktop in system.GetProperty("desktops").EnumerateArray())
        {
            var its = desktop.GetProperty("memory");
            Desktops.Add(new Part(desktop.GetProperty("name").GetString() ?? "",
                FeatureRow.SizeText(desktop.GetProperty("disk_bytes").GetInt64()),
                its.ValueKind == JsonValueKind.Object ? Kib(its, "private_kb", "shared_kb") : _text.Get("State_stopped")));
        }
    }

    private static string Kib(JsonElement memory, params string[] names) =>
        FeatureRow.SizeText(names.Sum(name => memory.GetProperty(name).GetInt64()) << 10);
}
