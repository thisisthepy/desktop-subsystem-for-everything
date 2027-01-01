using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
using Dsx.Settings.Core;

namespace Dsx.Settings;

/// <summary>What the app does on this computer itself: opening a page, and starting a kernel in a
/// terminal.</summary>
internal sealed class Shell : IKernels
{
    /// <summary>The version of this app.</summary>
    public static string Version =>
        typeof(Shell).Assembly.GetCustomAttribute<AssemblyInformationalVersionAttribute>()?.InformationalVersion ?? "";

    /// <summary>DSW and DSG have installers for x64 alone.</summary>
    public bool IsOffered(KernelKind kind) => RuntimeInformation.ProcessArchitecture == Architecture.X64;

    public bool IsInstalled(KernelKind kind) => File.Exists(kind.Locate(AppContext.BaseDirectory));

    public string? OpenPage() => Start(new ProcessStartInfo(KernelKind.Page) { UseShellExecute = true });

    /// <summary>The window stays once the kernel ended, so that what it said can be read.</summary>
    public string? Start(KernelKind kind) => Start(new ProcessStartInfo("cmd.exe")
    {
        Arguments = $"/k \"\"{kind.Locate(AppContext.BaseDirectory)}\"\"",
        UseShellExecute = true,
        WorkingDirectory = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile),
    });

    private static string? Start(ProcessStartInfo start)
    {
        try
        {
            Process.Start(start)?.Dispose();
            return null;
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            return $"{start.FileName}: {e.Message}";
        }
    }
}
