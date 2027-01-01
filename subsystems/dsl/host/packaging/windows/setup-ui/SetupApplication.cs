namespace Dsl.Setup
{
    using System;
    using System.Diagnostics;
    using System.IO;
    using System.Collections.Generic;
    using System.Text.RegularExpressions;
    using System.Threading.Tasks;
    using System.Windows;
    using System.Windows.Interop;
    using System.Windows.Threading;
    using Dsx.Setup;
    using WixToolset.BootstrapperApplicationApi;
    using ErrorEventArgs = WixToolset.BootstrapperApplicationApi.ErrorEventArgs;
    using StartupEventArgs = WixToolset.BootstrapperApplicationApi.StartupEventArgs;

    /// <summary>
    /// The bootstrapper application: it answers the Burn engine and drives the window.
    /// Engine callbacks arrive on the engine's thread; everything the window shows is handed
    /// to the window's own thread through its dispatcher.
    /// </summary>
    internal sealed class SetupApplication : BootstrapperApplication
    {
        /// <summary>The package's id in bundle.wxs.</summary>
        private const string PackageId = "DslPackage";

        private const int ErrorSuccess = 0;
        private const int ErrorInstallUserExit = 1602;
        private const int ErrorSuccessRebootInitiated = 1641;
        private const int ErrorSuccessRebootRequired = 3010;
        private const int HresultUserExit = unchecked((int)0x80070642);
        private const int HresultCancelled = unchecked((int)0x800704C7);
        private static readonly Regex ActionStart = new Regex(
            @"^Action\s+\d+:\d+:\d+:\s+(?<name>[^.]*)\.\s*(?<text>.*)$",
            RegexOptions.CultureInvariant | RegexOptions.Singleline);

        private readonly object progressLock = new object();

        private IBootstrapperCommand command;
        private IMbaCommand mbaCommand;
        private Dispatcher dispatcher;
        private MainWindow window;
        private HwndSource hiddenWindow;
        private IntPtr parentWindow;

        /// <summary>The cancel of the run, shared by the window's and the engine's threads.</summary>
        private readonly SetupRun run = new SetupRun();

        /// <summary>The computer's virtualization, read on a worker thread from the moment the
        /// window shows, so that Install never waits on the window's thread for WMI. Null when
        /// setup will not ask.</summary>
        private Task<VirtualizationScan> virtualization;

        /// <summary>"dsl install" while it runs, for the window's thread alone.</summary>
        private Process ubuntu;

        private bool ubuntuCancelled;
        private bool applied;
        private bool installed;
        private bool newerInstalled;

        /// <summary>A version of DSL is there that this one takes the place of.</summary>
        private bool updates;
        private bool autoClose;
        private bool restartRequired;
        private bool restartAccepted;
        private int result = ErrorSuccess;
        private string lastError;
        private string layoutDirectory;
        private int phases = 1;
        private int cacheProgress;
        private int executeProgress;

        internal IEngine Engine => this.engine;

        internal Display Display => this.command.Display;

        internal LaunchAction PlannedAction { get; private set; }

        internal string Version { get; private set; }

        /// <summary>The platform of the package this bundle carries: x64 or arm64.</summary>
        internal string PackageArchitecture { get; private set; }

        /// <summary>Where DSL's programs are: one copy for every user of the computer.</summary>
        internal static string ProgramFolder =>
            Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "DSL");

        /// <summary>DSX's settings app, which some packages do not have.</summary>
        private static string SettingsProgram => Path.Combine(ProgramFolder, "settings", "DsxSettings.exe");

        /// <summary>When the settings app opens after this run.</summary>
        internal SettingsOpening SettingsOpening { get; private set; }

        /// <summary>The folder of this user's distributions.</summary>
        internal static string DistributionsFolder =>
            Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "DSL", "distros");

        internal string LayoutDirectory => this.layoutDirectory;

        protected override void OnCreate(CreateEventArgs args)
        {
            base.OnCreate(args);
            this.command = args.Command;
        }

        protected override void OnStartup(StartupEventArgs args)
        {
            // Command line variables (DSL_ENABLE_VIRTUALIZATION=1) are the application's
            // to apply; the engine leaves them alone.
            this.mbaCommand = this.command.ParseCommandLine();
            try
            {
                var dataPath = this.command.BootstrapperApplicationDataPath;
                var data = string.IsNullOrEmpty(dataPath)
                    ? new BootstrapperApplicationData()
                    : new BootstrapperApplicationData(new FileInfo(dataPath));
                this.mbaCommand.SetOverridableVariables(data.Bundle.OverridableVariables, this.engine);
            }
            catch (Exception e)
            {
                this.Log("could not apply the command line variables: " + e.Message);
            }

            this.Version = this.engine.GetVariableVersion("WixBundleVersion");
            this.PackageArchitecture = this.ReadVariable("PackageArchitecture");

            base.OnStartup(args);
        }

        /// <summary>The window's thread: shows the window (unless quiet) and runs until setup ends.</summary>
        protected override void Run()
        {
            this.dispatcher = Dispatcher.CurrentDispatcher;
            this.Log("running the setup screens, display " + this.command.Display + ", action " + this.command.Action +
                     ", Windows build " + Palette.Build + (Palette.HasMica ? ", Mica and rounded corners" : ", solid background"));
            AppDomain.CurrentDomain.UnhandledException += (sender, e) => this.Log("failed: " + e.ExceptionObject);
            this.dispatcher.UnhandledException += (sender, e) =>
            {
                // A fault in the window must not leave the engine waiting forever.
                this.Log("failed: " + e.Exception);
                this.result = unchecked((int)0x8007064C); // ERROR_INSTALL_FAILURE
                e.Handled = true;
                // An engine held on an open question would wait for an answer that never comes.
                this.run.Finished();
                this.dispatcher.InvokeShutdown();
            };

            try
            {
                if (this.command.Display == Display.Full || this.command.Display == Display.Passive)
                {
                    this.window = new MainWindow(this);
                    this.window.Closed += (sender, e) => this.dispatcher.InvokeShutdown();
                    this.window.Show();
                    this.parentWindow = this.window.Handle;
                    this.Log("window manager answered: " + Palette.BackdropResult);
                    this.StartReadingVirtualization();
                }
                else
                {
                    // The engine wants a parent window for apply even when nothing is shown.
                    this.hiddenWindow = new HwndSource(new HwndSourceParameters("DslSetup") { Width = 0, Height = 0, WindowStyle = 0 });
                    this.parentWindow = this.hiddenWindow.Handle;
                }

                this.engine.Detect(this.parentWindow);
                Dispatcher.Run();
            }
            catch (Exception e)
            {
                this.Log("failed: " + e);
                this.result = unchecked((int)0x8007064C);
            }

            int exitCode = this.result;
            if ((exitCode & 0xFFFF0000) == unchecked((int)0x80070000))
            {
                exitCode &= 0xFFFF; // a plain Win32 error, not an HRESULT
            }

            if (exitCode == ErrorSuccess && this.restartRequired)
            {
                exitCode = this.restartAccepted ? ErrorSuccessRebootInitiated : ErrorSuccessRebootRequired;
            }

            if (this.SettingsOpening == SettingsOpening.Now)
            {
                this.OpenSettings();
            }

            this.hiddenWindow?.Dispose();
            this.run.Finished();
            this.engine.Quit(exitCode);
        }

        // ---- What the window asks for (on the window's thread) ----

        internal void Start(LaunchAction action)
        {
            this.PlannedAction = action;
            this.lastError = null;
            this.run.BeginPreparing();
            // The progress screen comes first, with Cancel: a cancel from here on stops the run.
            this.window?.ShowProgress(action);
            if (action == LaunchAction.Install || action == LaunchAction.Repair)
            {
                this.DecideVirtualization(() => this.Plan(action));
            }
            else
            {
                this.Plan(action);
            }
        }

        private void Plan(LaunchAction action)
        {
            if (!this.run.BeginPlanning())
            {
                this.Log("not planning " + action + ": setup was cancelled before it started");
                return;
            }

            try
            {
                this.engine.Plan(action);
            }
            catch (Exception e)
            {
                this.Log("could not plan: " + e.Message);
                this.Finish(e.HResult < 0 ? e.HResult : unchecked((int)0x8007064C));
            }
        }

        /// <summary>What the worker thread read, and the lines it would have logged, which the
        /// window's thread logs once it has the reading.</summary>
        private sealed class VirtualizationScan
        {
            public VirtualizationReading Reading;
            public List<string> Lines;
        }

        /// <summary>Starts reading the computer's virtualization on a worker thread when the full
        /// screens may ask about it: WMI (Win32_OptionalFeature above all) can take seconds, and
        /// on the window's thread it froze the window after Install. Nothing is read for quiet,
        /// passive, layout and help runs, or when the command line already says yes.</summary>
        private void StartReadingVirtualization()
        {
            var action = this.command.Action;
            if (this.command.Display != Display.Full || action == LaunchAction.Layout || action == LaunchAction.Help
                || VirtualizationOffer.IsYes(this.ReadVariable(VirtualizationOffer.Variable)))
            {
                return;
            }

            this.virtualization = Task.Run(() =>
            {
                var lines = new List<string>();
                VirtualizationReading reading;
                try
                {
                    reading = VirtualizationCheck.Read(lines.Add);
                }
                catch (Exception e)
                {
                    lines.Add("virtualization before installing: not read: " + e.Message);
                    reading = new VirtualizationReading();
                }

                return new VirtualizationScan { Reading = reading, Lines = lines };
            });
        }

        /// <summary>Virtualization being off does not stop setup. On the full screens, setup
        /// reads what it can, shows what is off, and lets the user choose: turn it on and install,
        /// install without turning it on, or cancel setup, which installs and changes nothing.
        /// The package then turns on, as the system, only the causes the user agreed to that read
        /// as off. A quiet or passive installation asks nothing and changes nothing unless the
        /// command line says DSL_ENABLE_VIRTUALIZATION=1. The window stays responsive while the
        /// reading finishes, and its Cancel ends setup before anything is asked.</summary>
        private void DecideVirtualization(Action next)
        {
            var commandLine = this.ReadVariable(VirtualizationOffer.Variable);
            bool interactive = this.command.Display == Display.Full && this.window != null;
            if (!interactive || VirtualizationOffer.IsYes(commandLine) || this.virtualization == null)
            {
                this.SetVirtualization(VirtualizationOffer.PropertyValue(interactive, commandLine, Array.Empty<string>(), false));
                next();
                return;
            }

            if (!this.virtualization.IsCompleted)
            {
                this.Log("waiting for the virtualization reading, with the window responsive");
            }

            // The task's completion is the event: its continuation comes back to the window's thread.
            this.virtualization.ContinueWith(
                done => this.OnWindowThread(() => this.AfterVirtualizationRead(done.Result, commandLine, next)),
                TaskContinuationOptions.ExecuteSynchronously);
        }

        private void AfterVirtualizationRead(VirtualizationScan scan, string commandLine, Action next)
        {
            foreach (var line in scan.Lines)
            {
                this.Log(line);
            }

            if (this.run.Phase != RunPhase.Preparing)
            {
                this.Log("setup was cancelled before the virtualization reading finished; nothing was asked");
                return;
            }

            var offered = VirtualizationOffer.Causes(scan.Reading);
            var choice = VirtualizationChoice.InstallWithoutTurningOn;
            if (offered.Count > 0)
            {
                choice = VirtualizationQuestion.Ask(this.window.Handle, VirtualizationOffer.Question(scan.Reading, offered), this.Log);
                this.Log("asked whether to turn on " + string.Join(", ", offered) + ": " + VirtualizationOffer.Describe(choice));
            }

            if (!VirtualizationOffer.Installs(choice))
            {
                // Nothing has been asked of the engine: setup ends here as cancelled, having
                // installed and changed nothing.
                this.run.Cancel();
                this.result = ErrorInstallUserExit;
                this.Log("setup cancelled at the virtualization question; nothing was installed or changed");
                this.window.Close();
                return;
            }

            this.SetVirtualization(VirtualizationOffer.PropertyValue(true, commandLine, offered, VirtualizationOffer.Agreed(choice)));
            next();
        }

        private void SetVirtualization(string value)
        {
            this.engine.SetVariableString(VirtualizationOffer.Variable, value, false);
            this.Log(VirtualizationOffer.Variable + " is " + value);
        }

        /// <summary>The Cancel button or Escape on the progress screen, at any time after Install:
        /// while setup prepares it ends setup, while the engine plans it stops the run before
        /// anything is applied, and while the engine applies it asks first.</summary>
        internal void RequestCancel()
        {
            if (this.CancelUbuntu())
            {
                return;
            }

            switch (this.run.Cancel())
            {
                case CancelStep.Ended:
                    this.Log("cancel before the engine was asked to do anything; setup ends having changed nothing");
                    this.Finish(HresultUserExit);
                    break;
                case CancelStep.Stopping:
                    this.Log("cancel while the engine plans; it will not apply");
                    this.window?.ShowCancelling();
                    break;
                case CancelStep.Ask:
                    this.ConfirmCancel();
                    break;
                case CancelStep.AlreadyStopping:
                    this.Log("cancel again; setup is already stopping or asking");
                    break;
                case CancelStep.Close:
                    this.Log("cancel with nothing running");
                    break;
            }
        }

        /// <summary>
        /// Asks "Stop setup?" while the engine applies. The engine is held from the moment the
        /// question opens: each of its progress callbacks waits for the answer before it goes on
        /// (an event the answer sets), so a yes always reaches it and a late one cannot be lost
        /// while the package finishes behind the question.
        /// </summary>
        private void ConfirmCancel()
        {
            this.Log("asking whether to stop setup; the engine waits for the answer");
            bool stop = this.command.Display != Display.Full || this.window == null ||
                MessageBox.Show(this.window, Text.ConfirmCancel, Text.Caption, MessageBoxButton.YesNo, MessageBoxImage.Question) == MessageBoxResult.Yes;
            this.run.Answer(stop);
            this.Log("answer to \"stop setup?\": " + (stop ? "yes, stopping" : "no, going on"));
            if (stop)
            {
                this.window?.ShowCancelling();
            }
        }

        /// <summary>The window is closing (the caption's close button, Alt+F4, or setup itself).
        /// Returns false to keep it open while the engine runs: a close after Install is a cancel,
        /// and the window closes once the engine has stopped.</summary>
        internal bool CanClose()
        {
            if (this.CancelUbuntu())
            {
                this.autoClose = true;
                return false;
            }

            switch (this.run.Cancel())
            {
                case CancelStep.Ended:
                    this.Log("closed before the engine was asked to do anything; setup ends having changed nothing");
                    this.result = ErrorInstallUserExit;
                    return true;
                case CancelStep.Stopping:
                    this.Log("closed while the engine plans; it will not apply, and the window closes when it has stopped");
                    this.autoClose = true;
                    this.window?.ShowCancelling();
                    return false;
                case CancelStep.Ask:
                    this.ConfirmCancel();
                    if (this.run.Canceled)
                    {
                        this.autoClose = true;
                    }

                    return false;
                case CancelStep.AlreadyStopping:
                    if (this.run.Canceled)
                    {
                        this.autoClose = true;
                    }

                    return false;
            }

            if (!this.applied && this.result == ErrorSuccess)
            {
                this.result = ErrorInstallUserExit;
            }

            return true;
        }

        /// <summary>A line from the window: a button pressed, or the window closing.</summary>
        internal void LogWindow(string line)
        {
            this.Log(line);
        }

        internal void AcceptRestart()
        {
            this.restartAccepted = true;
        }

        internal void OpenLog()
        {
            Open(this.ReadVariable("WixBundleLog"));
        }

        internal static void Open(string target)
        {
            if (string.IsNullOrEmpty(target))
            {
                return;
            }

            try
            {
                Process.Start(new ProcessStartInfo(target) { UseShellExecute = true })?.Dispose();
            }
            catch (Exception)
            {
                // Nothing to open it with; setup carries on.
            }
        }

        // ---- Detect ----

        protected override void OnDetectBegin(DetectBeginEventArgs args)
        {
            this.installed = args.RegistrationType == RegistrationType.Full;
            base.OnDetectBegin(args);
        }

        protected override void OnDetectRelatedBundle(DetectRelatedBundleEventArgs args)
        {
            if (args.RelationType == RelationType.Upgrade)
            {
                this.updates = true;
                this.newerInstalled |= this.engine.CompareVersions(args.Version, this.Version) > 0;
            }

            base.OnDetectRelatedBundle(args);
        }

        protected override void OnDetectComplete(DetectCompleteEventArgs args)
        {
            base.OnDetectComplete(args);
            int status = args.Status;
            this.OnWindowThread(() => this.AfterDetect(status));
        }

        private void AfterDetect(int status)
        {
            var display = this.command.Display;
            var action = this.command.Action;
            if (status < 0)
            {
                this.Finish(status);
                return;
            }

            if (action == LaunchAction.Help)
            {
                if (display == Display.Full)
                {
                    this.window.ShowHelp();
                }
                else
                {
                    this.Finish(ErrorSuccess);
                }

                return;
            }

            if (action == LaunchAction.Layout)
            {
                this.StartLayout();
                return;
            }

            if (display != Display.Full)
            {
                this.Start(action == LaunchAction.Unknown ? LaunchAction.Install : action);
                return;
            }

            if (action == LaunchAction.Uninstall && this.installed && this.command.Resume != ResumeType.Arp)
            {
                this.Start(LaunchAction.Uninstall);
            }
            else if (action == LaunchAction.Repair && this.installed)
            {
                this.Start(LaunchAction.Repair);
            }
            else if (this.installed)
            {
                this.window.ShowMaintenance();
            }
            else if (this.newerInstalled)
            {
                this.window.ShowNewer();
            }
            else
            {
                this.window.ShowInstall();
            }
        }

        private void StartLayout()
        {
            var folder = this.command.LayoutDirectory;
            if (string.IsNullOrEmpty(folder))
            {
                folder = Directory.GetCurrentDirectory();
            }

            this.layoutDirectory = folder;
            this.engine.SetVariableString("WixBundleLayoutDirectory", folder, false);
            this.Start(LaunchAction.Layout);
        }

        // ---- Plan and apply ----

        protected override void OnPlanBegin(PlanBeginEventArgs args)
        {
            base.OnPlanBegin(args);
            args.Cancel = this.run.Canceled;
        }

        protected override void OnPlanPackageBegin(PlanPackageBeginEventArgs args)
        {
            base.OnPlanPackageBegin(args);
            args.Cancel = this.run.Canceled;
        }

        protected override void OnPlanMsiPackage(PlanMsiPackageEventArgs args)
        {
            base.OnPlanMsiPackage(args);
            if (args.PackageId == PackageId)
            {
                // Every file of the package replaces the installed one, whatever its version
                // ("a" of REINSTALLMODE), as the package itself asks. Burn otherwise passes
                // REINSTALLMODE="muso" on the command line, which wins over the package's
                // property: a release installed over a development build of the same version
                // then kept that build's programs, since their versions are equal.
                args.FileVersioning = BOOTSTRAPPER_MSI_FILE_VERSIONING.All;
            }
        }

        protected override void OnPlanComplete(PlanCompleteEventArgs args)
        {
            base.OnPlanComplete(args);
            // A cancel while planning wins over whatever planning returned: setup never applies
            // once the user cancelled, and ends as cancelled.
            if (this.run.Canceled || args.Status < 0 || !this.run.BeginApplying())
            {
                bool cancelled = this.run.Canceled;
                int status = cancelled ? HresultUserExit : args.Status < 0 ? args.Status : HresultUserExit;
                this.Log(cancelled ? "cancelled while planning; nothing is applied" : "planning ended with 0x" + status.ToString("X8") + "; nothing is applied");
                this.OnWindowThread(() => this.Finish(status));
                return;
            }

            try
            {
                this.engine.Apply(this.parentWindow);
            }
            catch (Exception e)
            {
                // An engine that refuses to apply calls back no more, so setup ends here.
                this.Log("could not apply: " + e.Message);
                int status = e.HResult < 0 ? e.HResult : unchecked((int)0x8007064C);
                this.OnWindowThread(() => this.Finish(status));
            }
        }

        protected override void OnApplyBegin(ApplyBeginEventArgs args)
        {
            lock (this.progressLock)
            {
                this.phases = Math.Max(1, args.PhaseCount);
                this.cacheProgress = 0;
                this.executeProgress = 0;
            }

            this.OnWindowThread(() => this.window?.SetProgress(0, Text.ProgressPreparing));
            base.OnApplyBegin(args);
        }

        protected override void OnCacheAcquireProgress(CacheAcquireProgressEventArgs args)
        {
            this.CacheProgress(args.OverallPercentage);
            args.Cancel = this.run.Hold();
            base.OnCacheAcquireProgress(args);
        }

        protected override void OnCacheContainerOrPayloadVerifyProgress(CacheContainerOrPayloadVerifyProgressEventArgs args)
        {
            this.CacheProgress(args.OverallPercentage);
            args.Cancel = this.run.Hold();
            base.OnCacheContainerOrPayloadVerifyProgress(args);
        }

        protected override void OnCachePayloadExtractProgress(CachePayloadExtractProgressEventArgs args)
        {
            this.CacheProgress(args.OverallPercentage);
            args.Cancel = this.run.Hold();
            base.OnCachePayloadExtractProgress(args);
        }

        protected override void OnCacheVerifyProgress(CacheVerifyProgressEventArgs args)
        {
            this.CacheProgress(args.OverallPercentage);
            args.Cancel = this.run.Hold();
            base.OnCacheVerifyProgress(args);
        }

        protected override void OnCacheComplete(CacheCompleteEventArgs args)
        {
            this.CacheProgress(100);
            base.OnCacheComplete(args);
        }

        protected override void OnExecuteProgress(ExecuteProgressEventArgs args)
        {
            int percent;
            lock (this.progressLock)
            {
                this.executeProgress = args.OverallPercentage;
                percent = this.Overall();
            }

            this.ShowPercent(percent, null);
            args.Cancel = this.run.Hold();
            base.OnExecuteProgress(args);
        }

        protected override void OnProgress(ProgressEventArgs args)
        {
            args.Cancel = this.run.Hold();
            base.OnProgress(args);
        }

        protected override void OnExecutePackageBegin(ExecutePackageBeginEventArgs args)
        {
            if (args.ShouldExecute && !string.Equals(args.PackageId, PackageId, StringComparison.Ordinal))
            {
                // Anything but our package is the bundle of an older version being removed.
                this.ShowPercent(null, Text.ProgressPreviousVersion);
            }

            args.Cancel = this.run.Hold();
            base.OnExecutePackageBegin(args);
        }

        protected override void OnExecuteMsiMessage(ExecuteMsiMessageEventArgs args)
        {
            if (args.MessageType == InstallMessage.ActionStart)
            {
                var text = DescribeAction(args);
                if (!string.IsNullOrEmpty(text))
                {
                    this.ShowPercent(null, text + "…");
                }
            }

            if (this.run.Hold())
            {
                args.Result = Result.Cancel;
            }
            else if (args.MessageType == InstallMessage.User && (args.UIHint & 0xF) == 3 && this.command.Display == Display.Full)
            {
                // The one question the package asks: whether to end a distribution that is slow
                // to shut down. Without a user the package decides it itself.
                var answer = MessageBoxResult.Cancel;
                this.dispatcher.Invoke(() => answer = MessageBox.Show(this.window, Text.EndNow, Text.Caption,
                    MessageBoxButton.YesNoCancel, MessageBoxImage.Warning, MessageBoxResult.No));
                args.Result = (Result)answer;
                this.Log("asked whether to end the distributions: " + answer);
            }

            base.OnExecuteMsiMessage(args);
        }

        protected override void OnError(ErrorEventArgs args)
        {
            if (this.run.Canceled)
            {
                args.Result = Result.Cancel;
            }
            else if (args.ErrorType == ErrorType.HttpServerAuthentication || args.ErrorType == ErrorType.HttpProxyAuthentication)
            {
                args.Result = Result.TryAgain;
            }
            else
            {
                this.lastError = args.ErrorMessage;
                int buttons = args.UIHint & 0xF;
                // A plain message is shown on the failure screen; one that asks something
                // (retry, ignore) needs an answer now.
                if (this.command.Display == Display.Full && buttons != 0 && this.window != null)
                {
                    var box = buttons == 1 ? MessageBoxButton.OKCancel
                        : buttons == 3 ? MessageBoxButton.YesNoCancel
                        : buttons == 4 ? MessageBoxButton.YesNo
                        : MessageBoxButton.OK;
                    var answer = MessageBoxResult.None;
                    this.dispatcher.Invoke(() =>
                        answer = MessageBox.Show(this.window, args.ErrorMessage, Text.Caption, box, MessageBoxImage.Error));
                    if ((int)box == buttons)
                    {
                        args.Result = (Result)answer;
                    }
                }
            }

            base.OnError(args);
        }

        protected override void OnApplyComplete(ApplyCompleteEventArgs args)
        {
            base.OnApplyComplete(args);
            // An open "Stop setup?" holds the end too, so its answer is known before the result
            // is shown.
            this.run.Hold();
            bool tooLate = this.run.CancelTooLate(args.Status);
            this.run.Finished();
            if (tooLate)
            {
                this.Log("the user asked to stop after setup had finished; it could not be cancelled any more, and setup says so");
            }

            this.applied = true;
            this.result = args.Status;
            this.restartRequired = args.Restart == ApplyRestart.RestartRequired;

            var policy = this.mbaCommand.Restart;
            if (policy == Restart.Always || (this.restartRequired && policy == Restart.Automatic))
            {
                this.restartRequired = true;
                this.restartAccepted = true;
                args.Action = BOOTSTRAPPER_APPLYCOMPLETE_ACTION.Restart;
            }

            int status = args.Status;
            bool promptRestart = this.restartRequired && !this.restartAccepted && policy == Restart.Prompt;
            this.OnWindowThread(() => this.AfterApply(status, promptRestart, tooLate));
        }

        private void AfterApply(int status, bool promptRestart, bool tooLate)
        {
            if (this.window == null)
            {
                this.dispatcher.InvokeShutdown();
                return;
            }

            if (status >= 0)
            {
                this.SettingsOpening = !File.Exists(SettingsProgram)
                    ? SettingsOpening.Never
                    : SettingsAfterSetup.Decide(
                        this.command.Display == Display.Full,
                        this.PlannedAction == LaunchAction.Install,
                        this.updates,
                        this.restartRequired,
                        SettingsOpener.IsPerson());
                if (this.SettingsOpening == SettingsOpening.AfterRestart)
                {
                    this.OpenSettingsAtSignIn();
                }
            }

            // A stop that came too late is said on the screen, even when the window was to close
            // by itself: closing in silence would leave the user believing it was cancelled.
            if (tooLate && this.command.Display == Display.Full && !this.restartAccepted)
            {
                this.window.ShowCancelTooLate(this.PlannedAction, promptRestart);
                return;
            }

            if (this.ShowsFailure(status) && !this.autoClose)
            {
                this.window.ShowFailure(this.PlannedAction, this.lastError, false, promptRestart);
                return;
            }

            if (this.command.Display != Display.Full || this.autoClose || this.restartAccepted)
            {
                this.window.Close();
                return;
            }

            if (status >= 0)
            {
                // The settings app asks which distribution to have. Without it, setup installs the default one.
                if (this.PlannedAction == LaunchAction.Install && this.SettingsOpening == SettingsOpening.Never && !this.HasDistribution())
                {
                    this.InstallUbuntu(promptRestart);
                    return;
                }

                this.window.ShowSuccess(this.PlannedAction, promptRestart);
            }
            else
            {
                bool cancelled = status == HresultUserExit || status == HresultCancelled;
                this.window.ShowFailure(this.PlannedAction, cancelled ? null : this.lastError, cancelled, promptRestart);
            }
        }

        /// <summary>Whether this user has a distribution: DSL's list of them has a line.</summary>
        internal bool HasDistribution()
        {
            try
            {
                var list = Path.Combine(Path.GetDirectoryName(DistributionsFolder), "installed");
                return File.Exists(list) && File.ReadAllText(list).Trim().Length > 0;
            }
            catch (Exception e)
            {
                this.Log("could not read the list of distributions: " + e.Message);
                return true;
            }
        }

        /// <summary>Has DSL install its default distribution for the user, whom setup runs as. The
        /// window says how that went, and a cancel ends it and leaves DSL installed.</summary>
        private void InstallUbuntu(bool promptRestart)
        {
            this.window.ShowUbuntuProgress();
            try
            {
                var command = new Process
                {
                    StartInfo = new ProcessStartInfo(Path.Combine(ProgramFolder, "dsl.exe"), "install")
                    {
                        UseShellExecute = false,
                        CreateNoWindow = true,
                        RedirectStandardError = true,
                    },
                    EnableRaisingEvents = true,
                };
                var said = new System.Text.StringBuilder();
                command.ErrorDataReceived += (sender, e) => said.AppendLine(e.Data);
                command.Exited += (sender, e) =>
                {
                    // It also waits until all that was said is read.
                    command.WaitForExit();
                    int code = command.ExitCode;
                    this.Log("dsl install ended with " + code + ": " + said.ToString().Trim());
                    this.OnWindowThread(() => this.AfterUbuntu(code == 0, said.ToString(), promptRestart));
                };
                command.Start();
                this.ubuntu = command;
                command.BeginErrorReadLine();
            }
            catch (Exception e)
            {
                this.AfterUbuntu(false, e.Message, promptRestart);
            }
        }

        private void AfterUbuntu(bool installed, string said, bool promptRestart)
        {
            this.ubuntu?.Dispose();
            this.ubuntu = null;
            if (this.autoClose)
            {
                this.window.Close();
            }
            else
            {
                this.window.ShowUbuntu(installed, this.ubuntuCancelled ? null : said, promptRestart);
            }
        }

        /// <summary>Ends the installation of Ubuntu. Whether there was one to end.</summary>
        private bool CancelUbuntu()
        {
            if (this.ubuntu == null)
            {
                return false;
            }

            this.Log("ending dsl install");
            this.ubuntuCancelled = true;
            this.window.ShowCancelling();
            try
            {
                this.ubuntu.Kill();
            }
            catch (InvalidOperationException)
            {
                // It has ended, and says so next.
            }

            return true;
        }

        private void OpenSettings()
        {
            try
            {
                SettingsOpener.Open(SettingsProgram);
                this.Log("opened the settings app");
            }
            catch (Exception e)
            {
                this.Log("could not open the settings app: " + e.Message);
            }
        }

        private void OpenSettingsAtSignIn()
        {
            try
            {
                SettingsOpener.OpenAtSignIn(SettingsProgram, "DslSetupSettings");
            }
            catch (Exception e)
            {
                this.Log("could not have the settings app open after the restart: " + e.Message);
            }
        }

        /// <summary>Opens a shell in Ubuntu, in a window of the user's terminal.</summary>
        internal void OpenUbuntu()
        {
            try
            {
                Process.Start(new ProcessStartInfo(Path.Combine(ProgramFolder, "dsl.exe"), "shell --cd ~")
                {
                    UseShellExecute = true,
                    WorkingDirectory = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile),
                })?.Dispose();
            }
            catch (Exception e)
            {
                this.Log("could not open Ubuntu: " + e.Message);
            }
        }

        protected override void OnShutdown(ShutdownEventArgs args)
        {
            base.OnShutdown(args);
            if (this.restartAccepted && this.restartRequired)
            {
                this.Log("restarting the computer to finish");
                args.Action = BOOTSTRAPPER_SHUTDOWN_ACTION.Restart;
            }
        }

        // ---- Helpers ----

        /// <summary>
        /// Whether setup, which shows its progress alone, stays to say why it failed: `dsl update`
        /// ran it, and nothing else is left that could. What the user stopped needs no words.
        /// </summary>
        private bool ShowsFailure(int status)
        {
            return status < 0 && status != HresultUserExit && status != HresultCancelled
                && this.command.Display == Display.Passive && this.ReadVariable("DSL_SHOW_FAILURE") == "1";
        }

        /// <summary>Ends setup without applying anything (or after a failure before apply).</summary>
        private void Finish(int status)
        {
            this.result = status;
            this.run.Finished();
            if (this.window == null)
            {
                this.dispatcher.InvokeShutdown();
            }
            else if (this.autoClose)
            {
                // The window was closed while the engine planned; it closes now that it stopped.
                this.window.Close();
            }
            else if (status < 0 && (this.command.Display == Display.Full || this.ShowsFailure(status)))
            {
                bool cancelled = status == HresultUserExit || status == HresultCancelled;
                this.window.ShowFailure(this.PlannedAction, cancelled ? null : this.lastError, cancelled, false);
            }
            else
            {
                this.window.Close();
            }
        }

        private void CacheProgress(int overall)
        {
            int percent;
            lock (this.progressLock)
            {
                this.cacheProgress = overall;
                percent = this.Overall();
            }

            this.ShowPercent(percent, null);
        }

        private int Overall() => Math.Min(100, (this.cacheProgress + this.executeProgress) / this.phases);

        private void ShowPercent(int? percent, string detail)
        {
            if (this.window != null)
            {
                this.OnWindowThread(() => this.window.SetProgress(percent, detail));
            }
        }

        /// <summary>The words Windows Installer gives the action it is starting.</summary>
        private static string DescribeAction(ExecuteMsiMessageEventArgs args)
        {
            var match = ActionStart.Match(args.Message ?? string.Empty);
            if (match.Success)
            {
                return match.Groups["text"].Value.Trim();
            }

            return args.Data != null && args.Data.Count > 1 ? args.Data[1]?.Trim() : null;
        }

        private void OnWindowThread(Action action)
        {
            this.dispatcher?.BeginInvoke(action);
        }

        private string ReadVariable(string name)
        {
            try
            {
                return this.engine.ContainsVariable(name) ? this.engine.GetVariableString(name) : null;
            }
            catch (Exception)
            {
                return null;
            }
        }

        private void Log(string message)
        {
            this.engine.Log(LogLevel.Standard, "DslSetup: " + message);
        }
    }
}
