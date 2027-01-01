using System.Collections.ObjectModel;
using System.Globalization;

namespace Dsx.Settings.Core;

/// <summary>A row that shows one <typeparamref name="T"/>, and stays the same row while that
/// changes, so that the keyboard's focus and what is being typed stay too.</summary>
public abstract class Row<T> : Shown
{
    private T _value;

    protected Row(T value) => _value = value;

    public T Value
    {
        get => _value;
        internal set
        {
            // Nothing is drawn or typed over for a report of something else.
            if (!Same(_value, value))
            {
                _value = value;
                Updated();
                Changed();
            }
        }
    }

    protected virtual bool Same(T before, T after) => EqualityComparer<T>.Default.Equals(before, after);

    protected virtual void Updated()
    {
    }
}

public static class RowLists
{
    /// <summary>Makes <paramref name="rows"/> show <paramref name="values"/>, in their order. The
    /// row of a value that was shown stays; the others come and go.</summary>
    public static void Show<TRow, T>(this ObservableCollection<TRow> rows, IReadOnlyList<T> values,
        Func<T, object> key, Func<T, TRow> make) where TRow : Row<T>
    {
        var wanted = new HashSet<object>(values.Select(key));
        for (var i = rows.Count - 1; i >= 0; i--)
        {
            if (!wanted.Contains(key(rows[i].Value)))
            {
                rows.RemoveAt(i);
            }
        }
        for (var i = 0; i < values.Count; i++)
        {
            var at = i;
            while (at < rows.Count && !key(rows[at].Value).Equals(key(values[i])))
            {
                at++;
            }
            if (at == rows.Count)
            {
                rows.Insert(i, make(values[i]));
                continue;
            }
            if (at != i)
            {
                rows.Move(at, i);
            }
            rows[i].Value = values[i];
        }
    }
}

/// <summary>An installed system: its entry in the list, and its page.</summary>
public sealed class InstanceRow : Row<Instance>
{
    private readonly ITextSource _text;
    private readonly Action<string> _failed;

    public InstanceRow(Kind kind, ISubsystem program, ITextSource text, Action<string> failed, UpdateRow update,
        Instance value) : base(value)
    {
        Update = update;
        Kind = kind;
        Program = program;
        _text = text;
        _failed = failed;
        Features = new FeatureList(this, text);
        Usage = new Usage(this, text);
        Updated();
    }

    public Kind Kind { get; }
    internal ISubsystem Program { get; }

    public string Name => Value.Name;
    public string KindText => _text.Get("Kind_" + Kind.Tag);
    public string StateText => _text.Get("State_" + Value.State);
    public bool IsSandbox => Value.Sandbox;
    public string Problem => Value.Problem;
    public bool HasProblem => Value.Problem.Length > 0;
    public string Spoken => AccessibleText.ItemName(_text, Name, IsSandbox
        ? AccessibleText.ItemName(_text, _text.Get("Sandbox"), StateText)
        : StateText);

    /// <summary>Whether this one opens when none is named.</summary>
    public bool IsDefault => Value.Default;
    public bool IsNotDefault => !Value.Default;

    /// <summary>It is being started, shut down or removed, or its files are being moved or written to a
    /// file: nothing else of the kind can be asked of it.</summary>
    public bool IsBusy { get; private set; }
    public bool ShowsProgress => IsBusy || Value.State is "starting" or "stopping";
    public bool IsStopped => Value.State == "stopped";
    public bool IsRunning => Value.State == "running";
    public bool CanPress => !IsBusy;

    /// <summary>Starts one that is off, and one that runs again.</summary>
    public bool CanStart => !ShowsProgress;
    public bool CanStop => IsRunning && !IsBusy;
    public string StartText => _text.Get(IsStopped ? "Start" : "Restart");
    public string RemoveName => AccessibleText.ItemName(_text, _text.Get("Remove"), Name);
    public string RemoveQuestion => Format("Remove_Title", Name);
    public string RestartQuestion => Format("Restart_Title", Name);

    /// <summary>What the list says of how it is.</summary>
    public string ListState => _isRemoved ? _text.Get("Removing") : StateText;
    private bool _isRemoved;

    private string Format(string key, object value) => string.Format(CultureInfo.CurrentCulture, _text.Get(key), value);

    public ObservableCollection<OptionRow> Options { get; } = new();
    public ObservableCollection<PortRow> Ports { get; } = new();
    public bool HasNoPorts => Ports.Count == 0;
    public ObservableCollection<ShareRow> Shares { get; } = new();
    public ObservableCollection<FolderRow> Folders { get; } = new();
    public ObservableCollection<DesktopRow> Desktops { get; } = new();
    public bool HasDesktops => Desktops.Count > 0;
    public ObservableCollection<AttachedDiskRow> AttachedDisks { get; } = new();
    public bool HasAttachedDisks => AttachedDisks.Count > 0;
    public FeatureList Features { get; }
    public Usage Usage { get; }
    public UpdateRow Update { get; }

    /// <summary>The settings each page has, which are the same rows as in <see cref="Options"/>. One that no
    /// page names is on the first page, so that a newer program's is not lost.</summary>
    public ObservableCollection<OptionRow> GeneralOptions { get; } = new();
    public ObservableCollection<OptionRow> UserOptions { get; } = new();
    public ObservableCollection<OptionRow> NetworkOptions { get; } = new();
    public ObservableCollection<OptionRow> GpuOptions { get; } = new();

    /// <summary>Whether its subsystem says anything of the GPU, which it does where there is one for it.</summary>
    public bool HasGpu => GpuOptions.Count > 0;
    public bool HasFeaturesPage => HasGpu || Features.IsShown;

    // The lists of two equal reports are two lists.
    protected override bool Same(Instance before, Instance after) => false;

    protected override void Updated()
    {
        Options.Show(Value.Options, option => option.Name, option => new OptionRow(this, _text, option));
        Pick(UserOptions, name => name == "default-user");
        Pick(NetworkOptions, name => name is "host-name" or "hosts-file" or "resolv-conf" or "proxy");
        Pick(GpuOptions, name => name == "cuda-runtime");
        Pick(GeneralOptions, name =>
            name is not ("default-user" or "host-name" or "hosts-file" or "resolv-conf" or "proxy"
                or "cuda-runtime"));
        Ports.Show(Value.Ports, port => port.Word, port => new PortRow(this, _text, port));
        Shares.Show(Value.Shares, share => share.Name, share => new ShareRow(this, _text, share));
        Folders.Show(Value.Folders, folder => folder, folder => new FolderRow(this, folder));
        Desktops.Show(Value.Desktops ?? Array.Empty<Desktop>(), desktop => desktop.Id,
            desktop => new DesktopRow(this, _text, desktop));
        AttachedDisks.Show(Value.Disks ?? Array.Empty<AttachedDisk>(), disk => disk.Disk,
            disk => new AttachedDiskRow(this, disk));
        Features.Value = Value.Features;
        Usage.Told();
    }

    /// <summary>Has <paramref name="rows"/> be those of the settings that are its page's.</summary>
    private void Pick(ObservableCollection<OptionRow> rows, Func<string, bool> isIts)
    {
        var wanted = Options.Where(option => isIts(option.Value.Name)).ToList();
        if (!rows.SequenceEqual(wanted))
        {
            rows.Clear();
            wanted.ForEach(rows.Add);
        }
    }

    /// <summary>Has the subsystem change something of this system. What changed is told by its
    /// program, as any other change is.</summary>
    internal async Task<bool> DoAsync(string what, params string[] rest)
    {
        var why = await Program.DoAsync(new[] { what, Value.Id }.Concat(rest).ToArray());
        if (why is not null)
        {
            _failed(why);
        }
        return why is null;
    }

    /// <summary>Has the subsystem do what is of no system by its name.</summary>
    internal async Task TellAsync(params string[] words)
    {
        if (await Program.DoAsync(words) is { } why)
        {
            _failed(why);
        }
    }

    internal void Refuse(string why) => _failed(why);

    /// <summary>Does something that takes a while, with everything else of it waiting.</summary>
    private async Task WhileBusyAsync(Func<Task> work)
    {
        if (IsBusy)
        {
            return;
        }
        IsBusy = true;
        Changed();
        await work();
        IsBusy = false;
        Changed();
    }

    /// <summary>Starts it, after shutting down one that runs.</summary>
    public Task StartAsync() => WhileBusyAsync(async () =>
    {
        if (IsStopped || await DoAsync("stop"))
        {
            await DoAsync("start");
        }
    });

    public Task StopAsync() => WhileBusyAsync(() => DoAsync("stop"));

    /// <summary>Removes it with its files. The user was asked before.</summary>
    public Task RemoveAsync() => WhileBusyAsync(async () =>
    {
        _isRemoved = true;
        Changed();
        await DoAsync("remove");
        _isRemoved = false;
    });

    /// <summary>What the user is told before it is taken to <paramref name="folder"/>.</summary>
    public string MoveQuestion(string folder) => Format("Move_Text", PlaceIn(folder));

    /// <summary>Takes its files to a folder of its own in <paramref name="folder"/>.</summary>
    public Task MoveAsync(string folder) => WhileBusyAsync(() => DoAsync("move", PlaceIn(folder)));

    private string PlaceIn(string folder) => System.IO.Path.Combine(folder, Value.Id);

    /// <summary>What the file of a backup is called until the user names it.</summary>
    public string BackupName => Value.Id + ".tar.gz";

    /// <summary>Writes all its files to a file, compressed as the end of its name says.</summary>
    public Task BackUpAsync(string file) => WhileBusyAsync(() =>
    {
        bool Ends(string end) => file.EndsWith(end, StringComparison.OrdinalIgnoreCase);
        // The page asked the user first when it runs.
        return Ends(".gz") || Ends(".tgz") ? DoAsync("export", file, "--gzip", "--stop")
            : Ends(".xz") ? DoAsync("export", file, "--xz", "--stop")
            : DoAsync("export", file, "--stop");
    });

    /// <summary>The version of the kernel it runs on, or an empty text when nobody can say.</summary>
    public async Task<string> AskKernelAsync()
    {
        const string says = "kernel ";
        var (printed, _) = await Program.AskAsync("--version");
        var line = printed.Split('\n').FirstOrDefault(line => line.StartsWith(says, StringComparison.Ordinal));
        return line?.Substring(says.Length).Trim() ?? "";
    }

    public string Location => Value.Location;

    /// <summary>The most its files may take, as it is typed; empty without a limit.</summary>
    public string Limit
    {
        get
        {
            if (Value.Limit is not { } bytes)
            {
                return "";
            }
            var (number, unit) = bytes % (1L << 30) == 0 ? (bytes >> 30, "GB")
                : bytes % (1L << 20) == 0 ? (bytes >> 20, "MB")
                : (bytes, "");
            return number.ToString(CultureInfo.InvariantCulture) + unit;
        }
    }

    public async Task SetLimitAsync(string typed)
    {
        typed = typed.Trim();
        if (typed == Limit || !await DoAsync("limit", typed.Length == 0 ? "none" : typed))
        {
            Changed();
        }
    }

    /// <summary>Makes this system the one that opens when none is named.</summary>
    public async Task MakeDefaultAsync()
    {
        if (!await DoAsync("set-default"))
        {
            Changed();
        }
    }

    /// <summary>Shares one of the host's folders with this system.</summary>
    public Task AddFolderAsync(string folder) => DoAsync("share", folder, "on");
}

/// <summary>A desktop that a system has or can have.</summary>
public sealed class DesktopRow : Row<Desktop>
{
    private readonly InstanceRow _owner;
    private readonly ITextSource _text;
    private bool _busy;
    private bool _asks;

    public DesktopRow(InstanceRow owner, ITextSource text, Desktop value) : base(value)
    {
        _owner = owner;
        _text = text;
    }

    public string Title => Value.Name;

    /// <summary>How it is, and whether the programs that are installed in the system are in it: that is
    /// known before it is added.</summary>
    public string Detail
    {
        get
        {
            if (_asks)
            {
                return _text.Get("Desktop_Deletes");
            }
            var lines = new List<string>();
            if (Value.Added)
            {
                lines.Add(_text.Get(Value.State.Length > 0 ? "State_" + Value.State : "Desktop_Added"));
            }
            else if (Value.Recommended)
            {
                lines.Add(_text.Get("Desktop_Recommended"));
            }
            if (Value.Problem.Length > 0)
            {
                lines.Add(Value.Problem);
            }
            lines.Add(_text.Get(Value.KeepsPrograms ? "Desktop_Same" : "Desktop_Apart"));
            if (Value.NoticeIn(_text.Language) is { } notice)
            {
                lines.Add(notice);
            }
            return string.Join("\n", lines);
        }
    }

    public bool CanPress => !_busy;
    public bool OffersAdd => !Value.Added;
    public bool OffersRemove => Value.Added;
    public string RemoveText => _text.Get(_asks ? "Desktop_Delete" : "Feature_Remove");
    public string AddName => AccessibleText.ItemName(_text, _text.Get("Feature_Add"), Title);
    public string RemoveName => AccessibleText.ItemName(_text, RemoveText, Title);

    public Task AddAsync() => ChangeAsync("add");

    /// <summary>Removes it. One with files of its own says first that they are deleted, and goes with the
    /// next press.</summary>
    public Task RemoveAsync()
    {
        if (!Value.KeepsPrograms && !_asks)
        {
            _asks = true;
            Changed();
            return Task.CompletedTask;
        }
        return ChangeAsync("remove");
    }

    private async Task ChangeAsync(string what)
    {
        // What comes may take a while: the buttons wait for it.
        _busy = true;
        _asks = false;
        Changed();
        await _owner.DoAsync("desktop", what, Value.Id);
        _busy = false;
        Changed();
    }
}

/// <summary>The features of a system: those that are on this computer, or every one that a search
/// finds.</summary>
public sealed class FeatureList : Row<Features?>
{
    /// <summary>How many rows are drawn at once, and more each time the user asks.</summary>
    private const int Page = 100;

    private readonly InstanceRow _owner;
    private readonly ITextSource _text;
    private string _search = "";
    private int _most = Page;
    private int _found;
    private bool _busy;

    internal FeatureList(InstanceRow owner, ITextSource text) : base(null)
    {
        _owner = owner;
        _text = text;
    }

    public ObservableCollection<OptionRow> Options { get; } = new();
    public ObservableCollection<FeatureRow> Rows { get; } = new();

    /// <summary>Whether this system has any: one that was installed whole has none.</summary>
    public bool IsShown => Value is not null;

    public string AlwaysSize => FeatureRow.SizeText(Value?.Always ?? 0);
    public string SharedSize => FeatureRow.SizeText(Value?.Shared ?? 0);
    public bool HasNoMatch => _found == 0 && _search.Length > 0;
    public bool HasMore => _found > Rows.Count;
    public string Count => string.Format(CultureInfo.CurrentCulture, _text.Get("Features_Count"), Rows.Count, _found);
    public bool IsOffline => Value?.Offline.On == true;

    /// <summary>What turning it on brings, how far that is, or that it is done.</summary>
    public string OfflineText
    {
        get
        {
            if (Value?.Offline is not { } offline)
            {
                return "";
            }
            var (here, whole) = (FeatureRow.SizeText(offline.Here), FeatureRow.SizeText(offline.Whole));
            return offline switch
            {
                { On: false } => Format("Offline_Off", FeatureRow.SizeText(offline.Whole - offline.Here)),
                _ when offline.Here < offline.Whole => Format("Offline_Coming", here, whole),
                _ => Format("Offline_All", whole),
            };
        }
    }

    private string Format(string key, params object[] values) =>
        string.Format(CultureInfo.CurrentCulture, _text.Get(key), values);

    public bool CanSetOffline { get; private set; } = true;

    public async Task SetOfflineAsync(bool on)
    {
        // Without a distribution that runs, what comes may take a while.
        CanSetOffline = false;
        Changed();
        await _owner.DoAsync("option", "offline", on ? "on" : "off");
        CanSetOffline = true;
        Changed();
    }

    public bool CanRemoveUnchosen => !_busy && !IsOffline && Value?.All.Any(one => one.Size > 0 && !one.Chosen) == true;

    public string Search
    {
        get => _search;
        set
        {
            _search = value.Trim();
            _most = Page;
            Updated();
            Changed();
        }
    }

    public void ShowMore()
    {
        _most += Page;
        Updated();
        Changed();
    }

    // The lists of two equal reports are two lists.
    protected override bool Same(Features? before, Features? after) => before is null && after is null;

    protected override void Updated()
    {
        var found = (Value?.All ?? Array.Empty<Feature>()).Where(one => _search.Length > 0
            ? one.Name.IndexOf(_search, StringComparison.OrdinalIgnoreCase) >= 0
            : one.Size > 0).ToList();
        _found = found.Count;
        Options.Show(Value?.Options ?? Array.Empty<Option>(), option => option.Name,
            option => new OptionRow(_owner, _text, option));
        Rows.Show(found.Take(_most).ToList(), one => one.Name, one => new FeatureRow(_owner, _text, one));
    }

    public async Task RemoveUnchosenAsync()
    {
        _busy = true;
        Changed();
        await _owner.DoAsync("features", "remove", "--unchosen");
        _busy = false;
        Changed();
    }
}

/// <summary>A feature of a system.</summary>
public sealed class FeatureRow : Row<Feature>
{
    private readonly InstanceRow _owner;
    private readonly ITextSource _text;
    private bool _busy;

    public FeatureRow(InstanceRow owner, ITextSource text, Feature value) : base(value)
    {
        _owner = owner;
        _text = text;
    }

    private string Format(string key, object value) => string.Format(CultureInfo.CurrentCulture, _text.Get(key), value);

    public string Title => Value.Name;
    public string Size => Value.Size > 0 ? SizeText(Value.Size) : "";

    /// <summary>How it is, whose choice that was, and when it was used last.</summary>
    public string Detail
    {
        get
        {
            var detail = _text.Get("Feature_" + Value.State);
            if (Value.Chosen && Value.State != "always")
            {
                detail = AccessibleText.ItemName(_text, detail, _text.Get("Feature_Chosen"));
            }
            return LastUsed is { } day
                ? AccessibleText.ItemName(_text, detail, Format("Feature_Last", day.ToString("d", CultureInfo.CurrentCulture)))
                : detail;
        }
    }

    private DateTime? LastUsed => DateTime.TryParseExact(Value.LastUsed, "yyyy-MM-dd", CultureInfo.InvariantCulture,
        DateTimeStyles.None, out var day) ? day : null;

    public bool CanPress => !_busy;
    public bool OffersAdd => Value.State is "none" or "as used";
    public bool OffersRemove => Value.State is "as used" or "all";
    public string AddName => AccessibleText.ItemName(_text, _text.Get("Feature_Add"), Title);
    public string AddTip => Format("Feature_Comes", SizeText(Value.Comes));
    public string RemoveName => AccessibleText.ItemName(_text, _text.Get("Feature_Remove"), Title);
    public string RemoveTip => Format("Feature_Frees", SizeText(Value.Frees));

    public Task AddAsync() => ChangeAsync("add");
    public Task RemoveAsync() => ChangeAsync("remove");

    private async Task ChangeAsync(string what)
    {
        // What comes may take a while: the buttons wait for it.
        _busy = true;
        Changed();
        await _owner.DoAsync("features", what, Value.Name);
        _busy = false;
        Changed();
    }

    /// <summary>A size as Explorer writes it.</summary>
    internal static string SizeText(long bytes)
    {
        var (size, unit) = bytes >= 1L << 30 ? (bytes / (double)(1L << 30), "GB")
            : bytes >= 1L << 20 ? (bytes / (double)(1L << 20), "MB")
            : (bytes / 1024.0, "KB");
        return size.ToString(size < 10 ? "0.#" : "0", CultureInfo.CurrentCulture) + " " + unit;
    }
}

/// <summary>A setting of a system.</summary>
public sealed class OptionRow : Row<Option>
{
    private readonly InstanceRow _owner;
    private readonly ITextSource _text;

    public OptionRow(InstanceRow owner, ITextSource text, Option value) : base(value)
    {
        _owner = owner;
        _text = text;
    }

    public string Title => _text.Get("Option_" + Value.Name);
    public bool IsSwitch => Value.IsSwitch;
    public bool IsText => !Value.IsSwitch;
    public bool IsOn => Value.Value == "on";
    public string Text => Value.IsSwitch ? "" : Value.Value;
    /// <summary>Whether this is the default user, and nobody is yet.</summary>
    public bool NeedsUser => Value.Name == "default-user" && Text.Length == 0;
    public string SetUpName => AccessibleText.ItemName(_text, _text.Get("User_SetUp"), Title);

    /// <summary>Opens a terminal window that asks for the default user.</summary>
    public Task SetUpUserAsync() => _owner.DoAsync("set-up-user");

    /// <summary>Gives the setting the value that was typed. An empty one is what it is without a
    /// choice, except for a command, which there is then none of.</summary>
    public async Task SetTextAsync(string typed)
    {
        typed = typed.Trim();
        if (typed == Text || !await SetAsync(typed.Length > 0 || Value.Name == "boot-command" ? typed : "--reset"))
        {
            Changed();
        }
    }

    public async Task SetOnAsync(bool on)
    {
        if (!await SetAsync(on ? "on" : "off"))
        {
            Changed();
        }
    }

    private Task<bool> SetAsync(string value) => _owner.DoAsync("option", Value.Name, value);
}

/// <summary>A port of a system.</summary>
public sealed class PortRow : Row<Port>
{
    private readonly InstanceRow _owner;
    private readonly ITextSource _text;

    public PortRow(InstanceRow owner, ITextSource text, Port value) : base(value)
    {
        _owner = owner;
        _text = text;
    }

    private string Format(string key, object value) =>
        string.Format(CultureInfo.InvariantCulture, _text.Get(key), value);

    public string Title => Format("Port_Name", $"{Value.Number} ({(Value.Udp ? "UDP" : "TCP")})");
    public string ProgramText => Value.Listening ? Format("Port_Listening", Value.Program) : _text.Get("Port_Idle");
    public bool IsOpen => Value.Open;
    public string HostPort => Value.HostPort.ToString(CultureInfo.InvariantCulture);
    public string HostPortName => AccessibleText.ItemName(_text, _text.Get("Port_Host"), Title);
    public bool CanChange => Value.Changeable;
    public bool IsTaken => Value.Taken;
    public string TakenText => Format("Port_Taken", Value.HostPort);

    /// <summary>Opens or closes the port. The host's port stays the one chosen.</summary>
    public async Task SetOpenAsync(bool open)
    {
        if (!await _owner.DoAsync("port", Value.Word, open ? "on" : "off"))
        {
            Changed();
        }
    }

    /// <summary>Gives the port the number that was typed on the host.</summary>
    public async Task SetHostPortAsync(string typed)
    {
        typed = typed.Trim();
        if (typed == HostPort)
        {
            Changed();
            return;
        }
        if (!int.TryParse(typed, NumberStyles.None, CultureInfo.InvariantCulture, out var port) || port is < 1 or > 65535)
        {
            _owner.Refuse(_text.Get("Port_Invalid"));
            Changed();
            return;
        }
        if (!await _owner.DoAsync("port", Value.Word, Value.Open ? "on" : "off",
                port.ToString(CultureInfo.InvariantCulture)))
        {
            Changed();
        }
    }
}

/// <summary>The host's drives or one of its standard folders.</summary>
public sealed class ShareRow : Row<Share>
{
    private readonly InstanceRow _owner;
    private readonly ITextSource _text;

    public ShareRow(InstanceRow owner, ITextSource text, Share value) : base(value)
    {
        _owner = owner;
        _text = text;
    }

    public string Title => _text.Get("Share_" + Value.Name);
    public bool IsOn => Value.On;

    public async Task SetAsync(bool on)
    {
        if (!await _owner.DoAsync("share", Value.Name, on ? "on" : "off"))
        {
            Changed();
        }
    }
}

/// <summary>A folder of the host's that the user shared by its path.</summary>
public sealed class FolderRow : Row<string>
{
    private readonly InstanceRow _owner;

    public FolderRow(InstanceRow owner, string value) : base(value) => _owner = owner;

    public string Path => Value;

    public Task RemoveAsync() => _owner.DoAsync("share", Value, "off");
}

/// <summary>A disk that the user gave the system with <c>mount</c>.</summary>
public sealed class AttachedDiskRow : Row<AttachedDisk>
{
    private readonly InstanceRow _owner;

    public AttachedDiskRow(InstanceRow owner, AttachedDisk value) : base(value) => _owner = owner;

    public string Disk => Value.Disk;

    public string Where => Value.Where;

    protected override bool Same(AttachedDisk before, AttachedDisk after) =>
        (before.Disk, before.Where) == (after.Disk, after.Where);

    /// <summary>Has the computer have it back, once all that was written is on it.</summary>
    public Task DetachAsync() => _owner.TellAsync("unmount", Value.Disk);
}
