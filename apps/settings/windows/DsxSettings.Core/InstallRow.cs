using System.Globalization;
using System.IO;
using System.Text.Json;

namespace Dsx.Settings.Core;

/// <summary>A system that can be installed, and how far its installation is.</summary>
public sealed class InstallRow : Row<Offered>
{
    private readonly ITextSource _text;
    private readonly Action _changed;
    private CancellationTokenSource? _installing;
    private bool _isStopping;
    private string? _failure;
    private string? _folder;

    /// <summary><paramref name="changed"/> hears that an installation began or ended.</summary>
    public InstallRow(Kind kind, ISubsystem program, ITextSource text, Action changed, Offered value) : base(value)
    {
        Kind = kind;
        Program = program;
        _text = text;
        _changed = changed;
    }

    public Kind Kind { get; }
    internal ISubsystem Program { get; }

    // The lists of two equal reports are two lists.
    protected override bool Same(Offered before, Offered after) => false;

    public string Title => Value.Name;
    public string DownloadText => Format("Install_Size", FeatureRow.SizeText(Value.Download));
    public bool IsInstalling => _installing is not null;
    public bool CanCancel => IsInstalling && !_isStopping;
    public bool HasFailed => _failure is not null;

    /// <summary>It is in the list of the systems: it is being installed, or that failed.</summary>
    public bool IsListed => IsInstalling || HasFailed;

    /// <summary>How much of the download has come, in percent.</summary>
    public int Percent { get; private set; }

    /// <summary>Nothing says how far it is: before the download, and once all has come.</summary>
    public bool IsUnmeasured => Percent is 0 or 100;

    public string Detail
    {
        get
        {
            if (_isStopping)
            {
                return _text.Get("Install_Stopping");
            }
            if (_failure is not null)
            {
                return AccessibleText.Notice(_text, _text.Get("Install_Failed"), _failure);
            }
            return Percent switch
            {
                0 => _text.Get("Install_Preparing"),
                100 => _text.Get("Install_Making"),
                _ => Format("Install_Coming", Percent),
            };
        }
    }

    public string AgainName => AccessibleText.ItemName(_text, _text.Get("Guide_Retry"), Title);
    public string CancelName => AccessibleText.ItemName(_text, _text.Get("Cancel"), Title);
    public string ForgetName => AccessibleText.ItemName(_text, _text.Get("Close"), Title);

    private string Format(string key, object value) => string.Format(CultureInfo.CurrentCulture, _text.Get(key), value);

    /// <summary>Installs it, in a folder of its own in <paramref name="folder"/> or where systems are kept.
    /// It is an installed one once that is done. Gives why it was not, or null; one that was stopped was
    /// not.</summary>
    public async Task<string?> InstallAsync(string? folder)
    {
        if (IsInstalling)
        {
            return _text.Get("Install_Busy");
        }
        using var installing = new CancellationTokenSource();
        _installing = installing;
        _folder = folder;
        _failure = null;
        Percent = 0;
        Told();
        var words = new List<string> { "install", "--json" };
        if (folder is not null)
        {
            words.AddRange(new[] { "--location", Path.Combine(folder, Value.Id) });
        }
        words.Add(Value.Id);
        var why = await Program.WorkAsync(Read, installing.Token, words.ToArray());
        var wasStopped = installing.IsCancellationRequested;
        _installing = null;
        _isStopping = false;
        _failure = why;
        Told();
        return wasStopped ? _text.Get("Install_Stopped") : why;
    }

    /// <summary>Tries again, where it was to be.</summary>
    public Task<string?> AgainAsync() => InstallAsync(_folder);

    /// <summary>Stops the installation. What has come is kept for the next one.</summary>
    public void Cancel()
    {
        if (CanCancel)
        {
            _isStopping = true;
            Changed();
            _installing!.Cancel();
        }
    }

    /// <summary>Takes one that failed out of the list.</summary>
    public void Forget()
    {
        _failure = null;
        Told();
    }

    private void Told()
    {
        Changed();
        _changed();
    }

    private void Read(string line)
    {
        try
        {
            using var told = JsonDocument.Parse(line);
            Percent = told.RootElement.GetProperty("percent").GetInt32();
        }
        catch (Exception e) when (e is JsonException or KeyNotFoundException or InvalidOperationException or FormatException)
        {
            // A line that says nothing of it changes nothing of what is shown.
            return;
        }
        Changed();
    }
}
