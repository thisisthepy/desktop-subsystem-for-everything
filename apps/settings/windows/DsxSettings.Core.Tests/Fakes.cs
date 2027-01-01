using System.Text.Json;

namespace Dsx.Settings.Core.Tests;

/// <summary>A subsystem's program that says what a test has it say, and keeps what it was
/// asked to do.</summary>
internal sealed class FakeSubsystem : ISubsystem
{
    private Action<string>? _told;
    private TaskCompletionSource<string?>? _ends;

    public List<string> Asked { get; } = new();
    public string? Refuses { get; set; }
    public string Answers { get; set; } = "";
    public string Version { get; set; } = "0.1.0";
    public bool Followed => _told is not null;

    public Task<string?> DoAsync(params string[] arguments)
    {
        Asked.Add(string.Join(" ", arguments));
        return Task.FromResult(Refuses);
    }

    public async Task<(string Printed, string? Why)> AskAsync(params string[] arguments) =>
        (Answers, await DoAsync(arguments));

    /// <summary>What it was told besides the words: a line that nobody else may see.</summary>
    public List<string> Lines { get; } = new();

    public Task<string?> DoWithAsync(string line, params string[] arguments)
    {
        Lines.Add(line);
        return DoAsync(arguments);
    }

    private Action<string>? _works;
    private TaskCompletionSource<string?>? _worked;

    public Task<string?> WorkAsync(Action<string> told, CancellationToken cancel, params string[] arguments)
    {
        Asked.Add(string.Join(" ", arguments));
        _works = told;
        _worked = new TaskCompletionSource<string?>();
        cancel.Register(() => _worked.TrySetResult(null));
        return _worked.Task;
    }

    public void Work(int percent) => _works!($"{{\"percent\":{percent}}}");

    public void Worked(string? why) => _worked!.TrySetResult(why);

    /// <summary>Says that nothing or these are installed, and what else can be.</summary>
    public void Offer(bool guided, object[] instances, params object[] offered) => _told!(JsonSerializer.Serialize(
        new { version = Version, unreachable = false, instances, offered, guided, offered_user = "ana" }));

    public Task<string?> FollowAsync(Action<string> told, CancellationToken cancel)
    {
        _told = told;
        _ends = new TaskCompletionSource<string?>();
        cancel.Register(() => End(null));
        return _ends.Task;
    }

    public void End(string? why)
    {
        _told = null;
        _ends?.TrySetResult(why);
    }

    public void Say(bool unreachable, params object[] instances) =>
        _told!(JsonSerializer.Serialize(new { version = Version, unreachable, instances }));
}

/// <summary>A computer with an installer for DSW alone.</summary>
internal sealed class FakeKernels : IKernels
{
    public List<string> Asked { get; } = new();
    public string? Installed { get; set; }

    public bool IsOffered(KernelKind kind) => kind.Tag == "dsw";
    public bool IsInstalled(KernelKind kind) => kind.Tag == Installed;

    public string? OpenPage()
    {
        Asked.Add("page");
        return null;
    }

    public string? Start(KernelKind kind)
    {
        Asked.Add("start " + kind.Tag);
        return "no terminal";
    }
}
