namespace Dsx.Setup
{
    /// <summary>When setup opens the subsystem's settings app.</summary>
    internal enum SettingsOpening
    {
        Never,

        /// <summary>Once the window is closed on the last screen.</summary>
        Now,

        /// <summary>At the user's next sign-in: the installation is not usable before a
        /// restart.</summary>
        AfterRestart,
    }

    /// <summary>Opening the settings app after setup, so that a new user is not left wondering what
    /// comes next: plain C#, decided apart from the engine and Windows.</summary>
    internal static class SettingsAfterSetup
    {
        /// <summary>Only after a first installation on the full screens: a quiet or passive one
        /// shows nobody anything, and whoever updates has seen the app. And only for a
        /// <paramref name="person"/> (SettingsOpener.IsPerson): what the system account
        /// opened would not be the user's, or would have the system's rights.</summary>
        internal static SettingsOpening Decide(
            bool fullScreens, bool installs, bool replaces, bool restartPending, bool person) =>
            !fullScreens || !installs || replaces || !person ? SettingsOpening.Never
            : restartPending ? SettingsOpening.AfterRestart
            : SettingsOpening.Now;

        /// <summary>What starts <paramref name="program"/> as the user. An elevated setup hands it to
        /// the shell, which runs unelevated: a program started by setup itself would have setup's
        /// rights.</summary>
        internal static (string File, string Arguments) Command(string program, bool elevated) =>
            elevated ? ("explorer.exe", "\"" + program + "\"") : (program, "");
    }
}
