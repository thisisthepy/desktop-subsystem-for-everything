namespace Dsx.Setup
{
    using System;
    using System.IO;
    using WixToolset.BootstrapperApplicationApi;

    internal static class Program
    {
        /// <summary>
        /// Burn starts this process and talks to it over a pipe; Run returns when the engine
        /// is done with the application.
        /// </summary>
        private static int Main()
        {
            ManagedBootstrapperApplication.Run(new SetupApplication(new PlainSubsystem()));
            return 0;
        }
    }

    /// <summary>What this setup is called where no user reads it: every name here is one that something
    /// else knows it by.</summary>
    internal static class Names
    {
        /// <summary>The setup program, in its log lines and to UI Automation.</summary>
        internal const string Setup = "SubsystemSetup";

        /// <summary>The package's id in bundle.wxs.</summary>
        internal const string PackageId = "SubsystemPackage";

        /// <summary>Only a setup that offers to turn virtualization on has the variable in its bundle.</summary>
        internal const string VirtualizationVariable = "DSX_ENABLE_VIRTUALIZATION";
    }

    /// <summary>A subsystem that has programs in one folder and a command to start it by, and nothing to be
    /// chosen or changed. Its own words and colours are in its <c>Own.cs</c>.</summary>
    internal sealed class PlainSubsystem : Subsystem
    {
        /// <summary>The folder is not to be chosen: it has the rights that Program Files gives it.</summary>
        internal override string ProgramFolder =>
            Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), Text.Title);

        internal override string InstallText => Text.InstallText;

        /// <summary>The package changes no setting of Windows. The kernel's program says how the user turns on what
        /// it lacks.</summary>
        internal override bool OffersVirtualization => false;

        /// <summary>A package of this kind installs no settings app.</summary>
        internal override string SettingsProgram => null;

        internal override string SuccessText(LaunchAction action) =>
            action != LaunchAction.Uninstall ? Text.SuccessInstallText
            : Text.Kept == null ? Text.UninstalledText
            : Text.UninstalledText + " " + string.Format(Text.KeptText, Text.Kept);
    }
}
