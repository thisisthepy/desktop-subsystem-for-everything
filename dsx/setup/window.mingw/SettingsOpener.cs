namespace Dsx.Setup
{
    using System;
    using System.Diagnostics;
    using System.Security.Principal;
    using Microsoft.Win32;

    /// <summary>Has Windows open the settings app as <see cref="SettingsAfterSetup"/> decided. A setup
    /// with a window of its own compiles in these two files and does it in the same way.</summary>
    internal static class SettingsOpener
    {
        /// <summary>Whether setup runs for somebody at a desktop, and not as the system account, as the
        /// tools that administrators deploy programs with run it.</summary>
        internal static bool IsPerson()
        {
            using (var identity = WindowsIdentity.GetCurrent())
            {
                return Environment.UserInteractive && !identity.IsSystem;
            }
        }

        /// <summary>Opens <paramref name="program"/> now, as the user.</summary>
        internal static void Open(string program)
        {
            var (file, arguments) = SettingsAfterSetup.Command(program, IsElevated());
            Process.Start(new ProcessStartInfo(file, arguments) { UseShellExecute = true })?.Dispose();
        }

        /// <summary>Has Windows open <paramref name="program"/> once, when the user signs in after the
        /// restart. <paramref name="name"/> tells it from what other setups leave there.</summary>
        internal static void OpenAtSignIn(string program, string name)
        {
            using (var key = Registry.CurrentUser.CreateSubKey(@"Software\Microsoft\Windows\CurrentVersion\RunOnce"))
            {
                key.SetValue(name, "\"" + program + "\"");
            }
        }

        private static bool IsElevated()
        {
            using (var identity = WindowsIdentity.GetCurrent())
            {
                return new WindowsPrincipal(identity).IsInRole(WindowsBuiltInRole.Administrator);
            }
        }
    }
}
