namespace Dsx.Setup
{
    using System.Windows;
    using System.Windows.Controls;
    using WixToolset.BootstrapperApplicationApi;

    /// <summary>
    /// What a subsystem gives its setup program. The window, the run and the question about
    /// virtualization are the same for every subsystem; this is where they differ. Besides it, a
    /// subsystem compiles in its own <c>Names</c> (what the program, the package and the
    /// virtualization variable are called), its part of <c>Text</c>, its <c>Accent</c> colours,
    /// and the logo as <c>assets/logo.png</c> and <c>assets/logo.ico</c>.
    /// </summary>
    internal abstract class Subsystem
    {
        /// <summary>The setup this is part of: the engine's variables, and the log.</summary>
        internal SetupApplication Setup { get; set; }

        /// <summary>Where the programs are, or will be, installed.</summary>
        internal abstract string ProgramFolder { get; }

        /// <summary>The line under the program's folder that says where the data is, or null.</summary>
        internal virtual string DataLocation => null;

        /// <summary>What setup does, on its first screen.</summary>
        internal abstract string InstallText { get; }

        /// <summary>The command line's variables are applied, and nothing is shown or detected
        /// yet: the subsystem reads its own.</summary>
        internal virtual void Started()
        {
        }

        /// <summary>What this computer lacks, so that setup cannot go on; null when it can. Asked
        /// once, before anything is detected, planned or changed.</summary>
        internal virtual Refusal Refuses() => null;

        /// <summary>Whether setup asks to turn on what keeps the computer's hypervisor off. Its package
        /// then has to do it.</summary>
        internal virtual bool OffersVirtualization => true;

        /// <summary>A chip between the version and the architecture, or null.</summary>
        internal virtual UIElement OwnChip(MainWindow window) => null;

        /// <summary>The page Change opens before installing. Without one there is no Change.</summary>
        internal virtual IOptionsPage OptionsPage(MainWindow window) => null;

        /// <summary>What is said once <paramref name="action"/> (installing, repairing or
        /// uninstalling) is done.</summary>
        internal abstract string SuccessText(LaunchAction action);

        /// <summary>The settings app setup opens after a first installation, or null when the
        /// subsystem has none.</summary>
        internal abstract string SettingsProgram { get; }

        /// <summary>The installation is done and the last screen comes next (never for a quiet or
        /// passive one).</summary>
        internal virtual void Installed()
        {
        }
    }

    /// <summary>What a computer lacks: a title, and a sentence around a link to where to get it.</summary>
    internal sealed class Refusal
    {
        internal string Header { get; set; }

        internal string Before { get; set; }

        internal string Link { get; set; }

        internal string After { get; set; }

        internal string Url { get; set; }
    }

    /// <summary>A subsystem's own page of choices, with OK and Back in the window's footer.</summary>
    internal interface IOptionsPage
    {
        /// <summary>What the window shows.</summary>
        UIElement Element { get; }

        /// <summary>The field the keyboard focus goes to, its text selected.</summary>
        TextBox FirstField { get; }

        /// <summary>The page is about to show: fill it with what is chosen now.</summary>
        void Open();

        /// <summary>OK was pressed: keep the choices and return true, or say what is wrong and
        /// return false, which leaves the page open.</summary>
        bool Accept();
    }
}
