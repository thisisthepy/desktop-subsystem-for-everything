using System.Diagnostics;
using System.IO;
using System.Text;

namespace Dsx.Settings.Core;

/// <summary>A kind of system that DSX runs. Each kind has a program that lists its installed
/// systems, any number of them, and changes them; the app never talks to a service itself. A kind
/// that is added is one more entry of <see cref="All"/>.</summary>
public sealed record Kind(string Tag, string Program)
{
    public static readonly IReadOnlyList<Kind> All = new[] { new Kind("dsl", "dsl.exe") };

    /// <summary>Where this kind's program is: the app is in a folder of its own beside it. One
    /// next to the app itself is taken where the build put them together.</summary>
    public string Locate(string appFolder)
    {
        var above = Path.GetFullPath(Path.Combine(appFolder, "..", Program));
        return File.Exists(above) ? above : Path.Combine(appFolder, Program);
    }
}

/// <summary>A kind of system whose programs have an installer of their own and that has no settings yet:
/// what is there starts its kernel and no more. Its program is in a folder of its own beside the one this
/// app is installed in.</summary>
public sealed record KernelKind(string Tag, string Folder, string Program)
{
    public static readonly IReadOnlyList<KernelKind> All = new[]
    {
        new KernelKind("dsw", "DSW", "dsw-kernel.exe"),
        new KernelKind("dsg", "DSG", "dsg-kernel.exe"),
    };

    /// <summary>Where the project has the installers.</summary>
    public const string Page = "https://github.com/thisisthepy/desktop-subsystem-for-everything/releases";

    /// <summary>Where its program is once it is installed: this app is two folders below the one that has
    /// the folder of every subsystem.</summary>
    public string Locate(string appFolder) => Path.GetFullPath(Path.Combine(appFolder, "..", "..", Folder, Program));
}

/// <summary>A subsystem's program.</summary>
public interface ISubsystem
{
    /// <summary>Has it do something. Gives why it did not, or null.</summary>
    Task<string?> DoAsync(params string[] arguments);

    /// <summary>Has it answer something. Gives what it printed, and why it did not answer or
    /// null.</summary>
    Task<(string Printed, string? Why)> AskAsync(params string[] arguments);

    /// <summary>Has it do something with a line that nobody else may see, such as a password: the words a
    /// program is started with can be read by every other one. Gives why it did not, or null.</summary>
    Task<string?> DoWithAsync(string line, params string[] arguments);

    /// <summary>Gives each line it prints of what it has, now and at each change, until it ends or
    /// <paramref name="cancel"/> ends it. Gives why it could not be started, or null.</summary>
    Task<string?> FollowAsync(Action<string> told, CancellationToken cancel);

    /// <summary>Has it do something that takes a while, and gives each line it prints of how far that is.
    /// <paramref name="cancel"/> stops it. Gives why it was not done, or null when it was or was
    /// stopped.</summary>
    Task<string?> WorkAsync(Action<string> told, CancellationToken cancel, params string[] arguments);
}

/// <summary>Runs a subsystem's program with no window of its own.</summary>
public sealed class SubsystemProgram : ISubsystem
{
    private readonly string _path;
    private readonly string[] _before;

    /// <summary><paramref name="state"/> is the folder of another state than the user's own.</summary>
    public SubsystemProgram(string path, string? state)
    {
        _path = path;
        _before = state is null ? Array.Empty<string>() : new[] { "--state", state };
    }

    private Process? Start(IEnumerable<string> arguments, out string? why)
    {
        var process = new Process
        {
            StartInfo = new ProcessStartInfo(_path, CommandLine.Join(_before.Concat(arguments)))
            {
                UseShellExecute = false,
                CreateNoWindow = true,
                RedirectStandardInput = true,
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                StandardOutputEncoding = Encoding.UTF8,
                StandardErrorEncoding = Encoding.UTF8,
            },
        };
        try
        {
            process.Start();
            why = null;
            return process;
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            process.Dispose();
            why = $"{_path}: {e.Message}";
            return null;
        }
    }

    public async Task<string?> DoAsync(params string[] arguments) => (await AskAsync(arguments)).Why;

    public Task<(string Printed, string? Why)> AskAsync(params string[] arguments) => RunAsync(null, arguments);

    public async Task<string?> DoWithAsync(string line, params string[] arguments) =>
        (await RunAsync(line, arguments)).Why;

    private async Task<(string Printed, string? Why)> RunAsync(string? line, string[] arguments)
    {
        using var process = Start(arguments, out var why);
        if (process is null)
        {
            return ("", why);
        }
        try
        {
            if (line is not null)
            {
                // As UTF-8 and without a mark before it, whatever this computer's own encoding is.
                var bytes = new UTF8Encoding(false).GetBytes(line + "\n");
                await process.StandardInput.BaseStream.WriteAsync(bytes, 0, bytes.Length);
            }
            process.StandardInput.Close();
        }
        catch (IOException)
        {
            // It ended before it read the line, and says why.
        }
        var output = process.StandardOutput.ReadToEndAsync();
        var error = await process.StandardError.ReadToEndAsync();
        var printed = await output;
        // Both ends are closed: it ended, or is about to.
        await Task.Run(process.WaitForExit);
        return (printed, process.ExitCode == 0 ? null : error.Trim());
    }

    public async Task<string?> FollowAsync(Action<string> told, CancellationToken cancel)
    {
        using var process = Start(new[] { "settings", "--json", "--watch" }, out var why);
        if (process is null)
        {
            return why;
        }
        // What it could not reach it says in its lines as well.
        process.ErrorDataReceived += (_, _) => { };
        process.BeginErrorReadLine();
        await ReadAsync(process, told, cancel);
        return null;
    }

    public async Task<string?> WorkAsync(Action<string> told, CancellationToken cancel, params string[] arguments)
    {
        using var process = Start(arguments, out var why);
        if (process is null)
        {
            return why;
        }
        var error = process.StandardError.ReadToEndAsync();
        await ReadAsync(process, told, cancel);
        var said = await error;
        await Task.Run(process.WaitForExit);
        return process.ExitCode == 0 || cancel.IsCancellationRequested ? null : said.Trim();
    }

    /// <summary>Gives each line it prints. It ends when its input does, and so also when this app is gone
    /// however that ended.</summary>
    private static async Task ReadAsync(Process process, Action<string> told, CancellationToken cancel)
    {
        using (cancel.Register(process.StandardInput.Close))
        {
            while (await process.StandardOutput.ReadLineAsync() is { } line)
            {
                if (cancel.IsCancellationRequested)
                {
                    break;
                }
                told(line);
            }
        }
    }
}

/// <summary>A command line that a program splits into the same arguments again.</summary>
public static class CommandLine
{
    public static string Join(IEnumerable<string> arguments) => string.Join(" ", arguments.Select(Quote));

    private static string Quote(string argument)
    {
        if (argument.Length > 0 && !argument.Any(c => char.IsWhiteSpace(c) || c == '"'))
        {
            return argument;
        }
        // Backslashes are themselves unless a quote comes after them: then each pair is one.
        var line = new StringBuilder("\"");
        var backslashes = 0;
        foreach (var c in argument)
        {
            if (c == '\\')
            {
                backslashes++;
                continue;
            }
            line.Append('\\', c == '"' ? backslashes * 2 + 1 : backslashes).Append(c);
            backslashes = 0;
        }
        return line.Append('\\', backslashes * 2).Append('"').ToString();
    }
}
