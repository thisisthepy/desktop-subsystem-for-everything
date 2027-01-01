namespace Dsl.Setup
{
    using System;
    using System.ComponentModel;
    using System.Linq;
    using System.Windows;
    using System.Windows.Automation;
    using System.Windows.Automation.Peers;
    using System.Windows.Controls;
    using System.Windows.Documents;
    using System.Windows.Interop;
    using System.Windows.Media;
    using System.Windows.Media.Imaging;
    using Shape = System.Windows.Shapes.Shape;
    using WixToolset.BootstrapperApplicationApi;

    /// <summary>
    /// The one setup window. Every screen shares the caption, the hero and the footer; a
    /// screen is the panel under the hero and the buttons in the footer.
    /// </summary>
    public partial class MainWindow : Window
    {
        private const int WmSettingChange = 0x001A;
        private readonly SetupApplication app;
        private bool dark;
        private Screen screen;

        internal MainWindow(SetupApplication app)
        {
            this.app = app;
            this.InitializeComponent();
            // The window's language picks the font WPF falls back to for the characters Segoe UI
            // lacks: Yu Gothic for Japanese, Microsoft YaHei or JhengHei for Chinese, Malgun
            // Gothic for Korean, so each draws in its own forms.
            this.Language = System.Windows.Markup.XmlLanguage.GetLanguage(Text.Language.Tag);
            this.dark = Palette.IsDark();
            Palette.Apply(this, this.dark);
            if (!Palette.HasMica)
            {
                // Without Mica a full glass frame would show black; keep a 1 px edge so the
                // window manager still draws the shadow.
                this.Chrome.GlassFrameThickness = new Thickness(0, 0, 0, 1);
            }

            this.Icon = BitmapFrame.Create(new Uri("pack://application:,,,/assets/logo.ico"));
            this.CaptionIcon.Source = IconFrame(16);
            this.Fill();
            this.Show(Screen.Detecting);
        }

        private enum Screen
        {
            Detecting,
            Install,
            Maintenance,
            Progress,
            Result,
            Help,
        }

        internal IntPtr Handle => new WindowInteropHelper(this).Handle;

        // ---- Screens ----

        internal void ShowInstall()
        {
            this.Show(Screen.Install);
        }

        internal void ShowMaintenance()
        {
            this.MaintenanceLocation.Text = string.Format(Text.InstalledLocation, SetupApplication.ProgramFolder);
            this.Show(Screen.Maintenance);
        }

        internal void ShowNewer()
        {
            this.SetResult(Badge.Info, Text.NewerHeader, Text.NewerText, false);
            this.Show(Screen.Result, close: true);
            this.Announce(ScreenReader.Announcement(Text.NewerHeader, Text.NewerText));
        }

        internal void ShowHelp()
        {
            this.Show(Screen.Help, close: true);
        }

        internal void ShowProgress(LaunchAction action)
        {
            this.ProgressTitle.Text =
                action == LaunchAction.Uninstall ? Text.ProgressUninstall
                : action == LaunchAction.Repair ? Text.ProgressRepair
                : action == LaunchAction.Layout ? Text.ProgressLayout
                : Text.ProgressInstall;
            // The bar is named for what it measures, so a screen reader says "Installing, 40".
            AutomationProperties.SetName(this.Progress, this.ProgressTitle.Text);
            this.Progress.Value = 0;
            this.Progress.IsIndeterminate = false;
            this.ProgressPercent.Text = "0%";
            Show(this.ProgressDetail, Text.ProgressPreparing);
            this.CancelButton.IsEnabled = true;
            this.Show(Screen.Progress);
        }

        /// <summary>DSL is installed, and installs Ubuntu now.</summary>
        internal void ShowUbuntuProgress()
        {
            this.ProgressTitle.Text = Text.ProgressUbuntu;
            AutomationProperties.SetName(this.Progress, Text.ProgressUbuntu);
            this.Progress.IsIndeterminate = true;
            this.ProgressPercent.Text = string.Empty;
            Show(this.ProgressDetail, Text.ProgressUbuntuDetail);
            this.CancelButton.IsEnabled = true;
            this.Show(Screen.Progress);
        }

        /// <summary>How the installation of Ubuntu went; DSL itself is installed either way.
        /// <paramref name="said"/> is null when the user stopped it.</summary>
        internal void ShowUbuntu(bool installed, string said, bool restart)
        {
            var title = installed ? Text.UbuntuReady : said == null ? Text.SuccessInstall : Text.UbuntuFailed;
            var text = installed ? Text.ReadyText : Text.NoDistributionText;
            if (!installed && !string.IsNullOrWhiteSpace(said))
            {
                text = said.Trim() + "\n" + text;
            }

            this.SetResult(installed ? Badge.Success : Badge.Info, title, text, restart);
            this.Show(Screen.Result, done: !restart && !installed, close: restart || installed, restart: restart, open: installed && !restart);
            this.Announce(ScreenReader.Announcement(title, text, restart ? Text.RestartText : null));
        }

        internal void SetProgress(int? percent, string detail)
        {
            if (percent.HasValue)
            {
                this.Progress.Value = percent.Value;
                this.ProgressPercent.Text = percent.Value + "%";
            }

            if (detail != null && this.CancelButton.IsEnabled)
            {
                Show(this.ProgressDetail, detail);
            }
        }

        internal void ShowCancelling()
        {
            Show(this.ProgressDetail, Text.ProgressCancelling);
            this.CancelButton.IsEnabled = false;
        }

        internal void ShowSuccess(LaunchAction action, bool restart)
        {
            string title;
            string text;
            switch (action)
            {
                case LaunchAction.Uninstall:
                    title = Text.SuccessUninstall;
                    text = string.Format(Text.UninstalledText, SetupApplication.DistributionsFolder);
                    break;
                case LaunchAction.Repair:
                    title = Text.SuccessRepair;
                    text = this.app.HasDistribution() ? Text.ReadyText : Text.NoDistributionText;
                    break;
                case LaunchAction.Layout:
                    title = Text.SuccessLayout;
                    text = string.Format(Text.SuccessLayoutText, this.app.LayoutDirectory);
                    break;
                default:
                    title = Text.SuccessInstall;
                    text = this.app.SettingsOpening == Dsx.Setup.SettingsOpening.Now ? Text.SettingsNext
                        : this.app.SettingsOpening == Dsx.Setup.SettingsOpening.AfterRestart ? Text.SettingsAfterRestart
                        : Text.ReadyText;
                    break;
            }

            this.SetResult(Badge.Success, title, text, restart);
            this.Show(Screen.Result, done: !restart, close: restart, restart: restart);
            this.Announce(ScreenReader.Announcement(title, text, restart ? Text.RestartText : null));
        }

        /// <summary>
        /// The user asked to stop, but the engine had already finished: what was done stays
        /// done. The screen says so rather than closing or showing "Installed" as if nothing had
        /// been asked, and it does not go on to Ubuntu as a finished installation does.
        /// </summary>
        internal void ShowCancelTooLate(LaunchAction action, bool restart)
        {
            var title =
                action == LaunchAction.Uninstall ? Text.SuccessUninstall
                : action == LaunchAction.Repair ? Text.SuccessRepair
                : action == LaunchAction.Layout ? Text.SuccessLayout
                : Text.SuccessInstall;
            this.SetResult(Badge.Info, title, Text.CancelTooLate, restart);
            this.Show(Screen.Result, done: !restart, close: restart, restart: restart);
            this.Announce(ScreenReader.Announcement(title, Text.CancelTooLate, restart ? Text.RestartText : null));
        }

        internal void ShowFailure(LaunchAction action, string message, bool cancelled, bool restart)
        {
            var title = action == LaunchAction.Uninstall ? Text.FailureUninstall : Text.FailureInstall;
            this.SetResult(Badge.Error, title, null, restart);
            var text = this.ResultText.Inlines;
            string announcement;
            if (cancelled)
            {
                text.Add(new Run(Text.FailureCancelled));
                announcement = ScreenReader.Announcement(title, Text.FailureCancelled, restart ? Text.RestartText : null);
            }
            else
            {
                if (!string.IsNullOrWhiteSpace(message))
                {
                    text.Add(new Run(message.Trim()));
                    text.Add(new Run(" "));
                }

                text.Add(new Run(Text.FailureLogBefore));
                text.Add(this.Link(Text.FailureLogLink, this.app.OpenLog));
                text.Add(new Run(Text.FailureLogAfter));
                announcement = ScreenReader.Announcement(title, message,
                    Text.FailureLogBefore + Text.FailureLogLink + Text.FailureLogAfter, restart ? Text.RestartText : null);
            }

            this.Show(Screen.Result, close: true, restart: restart);
            this.Announce(announcement);
        }

        /// <summary>
        /// Tells a screen reader how setup went, once the result screen is laid out. A UI
        /// Automation notification where the .NET Framework has one (4.8 and later); on 4.7.2 the
        /// result title is a live region, which is told that it changed.
        /// </summary>
        private void Announce(string words)
        {
            this.Dispatcher.BeginInvoke(System.Windows.Threading.DispatcherPriority.ContextIdle, new Action(() =>
            {
                var peer = UIElementAutomationPeer.FromElement(this.ResultTitle)
                    ?? UIElementAutomationPeer.CreatePeerForElement(this.ResultTitle);
                if (peer == null || RaiseNotification(peer, words))
                {
                    return;
                }

                AutomationProperties.SetName(this.ResultTitle, words);
                peer.RaiseAutomationEvent(AutomationEvents.LiveRegionChanged);
            }));
        }

        /// <summary>
        /// Raises a UI Automation notification with the words. The method came in .NET Framework
        /// 4.8, after the 4.7.2 this window is built for, so it is looked up on the framework it
        /// runs on. False when that framework has none.
        /// </summary>
        private static bool RaiseNotification(AutomationPeer peer, string words)
        {
            var method = typeof(AutomationPeer).GetMethod("RaiseNotificationEvent");
            var parameters = method?.GetParameters();
            if (parameters == null || parameters.Length != 4 || !parameters[0].ParameterType.IsEnum || !parameters[1].ParameterType.IsEnum)
            {
                return false;
            }

            try
            {
                var kind = Enum.Parse(parameters[0].ParameterType, "ActionCompleted");
                var processing = Enum.Parse(parameters[1].ParameterType, "ImportantMostRecent");
                method.Invoke(peer, new object[] { kind, processing, words, "DslSetupResult" });
                return true;
            }
            catch (Exception e) when (e is ArgumentException || e is System.Reflection.TargetInvocationException)
            {
                return false;
            }
        }

        /// <summary>
        /// Moves the keyboard focus to the new screen's first control, so that a keyboard or
        /// screen reader user is not left on a button the screen has just hidden.
        /// </summary>
        private void FocusFirstControl(Screen screen)
        {
            var first = ScreenReader.FirstControl<UIElement>(
                new UIElement[0],
                this.Footer.Children.OfType<Button>(),
                c => c.Visibility == Visibility.Visible && c.IsEnabled,
                c => c is Button button && button.IsDefault);
            if (first != null)
            {
                // The focus scope keeps it too, so the window gives it back when it is activated.
                System.Windows.Input.FocusManager.SetFocusedElement(this, first);
                first.Focus();
            }
        }

        private void Show(Screen screen, bool done = false, bool close = false, bool restart = false, bool open = false)
        {
            this.Hero.Visibility = screen == Screen.Help ? Visibility.Collapsed : Visibility.Visible;
            this.InstallPanel.Visibility = Visible(screen == Screen.Install || screen == Screen.Detecting);
            this.MaintenancePanel.Visibility = Visible(screen == Screen.Maintenance);
            this.ProgressPanel.Visibility = Visible(screen == Screen.Progress);
            this.ResultPanel.Visibility = Visible(screen == Screen.Result);
            this.HelpPanel.Visibility = Visible(screen == Screen.Help);

            bool passive = this.app.Display != Display.Full && screen != Screen.Result;
            this.CancelButton.Visibility = Visible(screen == Screen.Detecting || screen == Screen.Install || screen == Screen.Progress);
            this.CloseButton.Visibility = Visible(screen == Screen.Maintenance || close);
            this.UninstallButton.Visibility = Visible(screen == Screen.Maintenance);
            this.RepairButton.Visibility = Visible(screen == Screen.Maintenance);
            this.OpenButton.Visibility = Visible(open);
            this.RestartButton.Visibility = Visible(restart);
            this.InstallButton.Visibility = Visible(screen == Screen.Detecting || screen == Screen.Install);
            this.InstallButton.IsEnabled = screen == Screen.Install;
            this.DoneButton.Visibility = Visible(done);

            // Enter presses the screen's main button; Escape its way out.
            this.InstallButton.IsDefault = screen == Screen.Install;
            this.OpenButton.IsDefault = open;
            this.RepairButton.IsDefault = screen == Screen.Maintenance;
            this.DoneButton.IsDefault = done;
            this.RestartButton.IsDefault = restart;
            this.CancelButton.IsCancel = this.CancelButton.Visibility == Visibility.Visible;
            this.CloseButton.IsCancel = !this.CancelButton.IsCancel;

            if (passive)
            {
                // Passive setup shows progress only: nothing to choose, only Cancel.
                foreach (var button in this.Footer.Children.OfType<Button>().Where(b => b != this.CancelButton))
                {
                    button.Visibility = Visibility.Collapsed;
                }
            }

            this.screen = screen;
            this.FocusFirstControl(screen);
        }

        private enum Badge
        {
            Success,
            Error,
            Info,
        }

        private void SetResult(Badge badge, string title, string text, bool restart)
        {
            this.ResultBadge.SetResourceReference(Shape.FillProperty,
                badge == Badge.Success ? "Accent" : badge == Badge.Error ? "Critical" : "Neutral");
            this.ResultGlyph.SetResourceReference(Shape.StrokeProperty,
                badge == Badge.Success ? "AccentText" : badge == Badge.Error ? "CriticalText" : "NeutralText");
            this.ResultGlyph.Data = Geometry.Parse(
                badge == Badge.Success ? "M3.5,8.5 L6.5,11.5 L12.5,4.5"
                : badge == Badge.Error ? "M5.5,5.5 L10.5,10.5 M10.5,5.5 L5.5,10.5"
                : "M8,7.5 L8,11.5 M8,4.6 L8,4.7");
            Show(this.ResultTitle, title);
            this.ResultText.Inlines.Clear();
            if (text != null)
            {
                this.AddWithCode(this.ResultText.Inlines, Words(text));
                AutomationProperties.SetName(this.ResultText, text);
            }

            this.ResultRestart.Visibility = Visible(restart);
        }

        /// <summary>A text that wraps, made to wrap only between words in Korean, as Korean is
        /// read: WPF would otherwise break a line between any two Hangul syllables.</summary>
        private static string Words(string text) =>
            Text.Language == UiLanguage.Korean ? KoreanWords.Keep(text) : text;

        /// <summary>Draws <paramref name="text"/> in <paramref name="block"/> with Korean words
        /// kept whole, and names the block with the plain text, so a screen reader and UI
        /// Automation get no word joiners.</summary>
        private static void Show(TextBlock block, string text)
        {
            block.Text = Words(text);
            AutomationProperties.SetName(block, text);
        }

        // ---- Filling in ----

        private void Fill()
        {
            this.Title = Text.Caption;
            this.CaptionTitle.Text = Text.Caption;
            this.HeroTitle.Text = Text.Title;
            this.HeroPublisher.Text = Text.Publisher;
            this.VersionChip.Text = string.Format(Text.VersionChip, this.app.Version);
            this.ArchitectureChip.Text = Text.Architecture(this.app.PackageArchitecture);
            this.LocationHeader.Text = Text.LocationHeader;
            this.LocationProgram.Text = SetupApplication.ProgramFolder;
            Show(this.InstallText, Text.InstallText);
            this.LegalText.Inlines.Add(new Run(Words(Text.LegalBefore)));
            this.LegalText.Inlines.Add(this.Link(Text.LegalLink, () => SetupApplication.Open(Text.LicenseUrl)));
            this.LegalText.Inlines.Add(new Run(Words(Text.LegalAfter)));
            AutomationProperties.SetName(this.LegalText, Text.LegalBefore + Text.LegalLink + Text.LegalAfter);
            this.WinFspText.Inlines.Add(new Run(Words(Text.WinFspBefore)));
            this.WinFspText.Inlines.Add(this.Link(Text.WinFspNotice, () => SetupApplication.Open(Text.WinFspUrl)));
            AutomationProperties.SetName(this.WinFspText, Text.WinFspBefore + Text.WinFspNotice);
            Show(this.MaintenanceDistributions, string.Format(Text.DistributionsStay, SetupApplication.DistributionsFolder));
            Show(this.MaintenanceText, Text.ModifyText);
            this.HelpText.Text = Text.HelpText;
            Show(this.ResultRestart, Text.RestartText);
            this.HelpHeader.Text = Text.HelpHeader;
            this.CancelButton.Content = Text.CancelButton;
            this.CloseButton.Content = Text.CloseButton;
            this.UninstallButton.Content = Text.UninstallButton;
            this.RepairButton.Content = Text.RepairButton;
            this.OpenButton.Content = Text.OpenUbuntuButton;
            this.RestartButton.Content = Text.RestartButton;
            this.InstallButton.Content = Text.InstallButton;
            this.DoneButton.Content = Text.DoneButton;
            AutomationProperties.SetName(this.CaptionMinimize, Text.Minimize);
            AutomationProperties.SetName(this.CaptionClose, Text.CloseButton);
            // The logo is an image to a screen reader; it says whose it is.
            AutomationProperties.SetName(this.CaptionIcon, Text.Logo);
            AutomationProperties.SetName(this.HeroLogo, Text.Logo);
            // The progress bar's name until a task names it for what it measures.
            AutomationProperties.SetName(this.Progress, Text.ProgressInstall);
        }

        private Hyperlink Link(string text, Action open)
        {
            var link = new Hyperlink(new Run(text)) { Style = (Style)this.FindResource("LinkStyle") };
            link.Click += (sender, e) => open();
            return link;
        }

        /// <summary>Adds the text, showing a command in it as code in a chip.</summary>
        private void AddWithCode(InlineCollection inlines, string text)
        {
            var command = Text.Commands.FirstOrDefault(c => text.Contains(c));
            if (command == null)
            {
                inlines.Add(new Run(text));
                return;
            }

            int at = text.IndexOf(command, StringComparison.Ordinal);
            inlines.Add(new Run(text.Substring(0, at)));
            var code = new TextBlock
            {
                Text = command,
                FontFamily = (FontFamily)this.FindResource("CodeFont"),
                FontSize = 12,
                LineHeight = 16,
                LineStackingStrategy = LineStackingStrategy.BlockLineHeight,
            };
            code.SetResourceReference(TextBlock.ForegroundProperty, "TextSecondary");
            var chip = new Border { CornerRadius = new CornerRadius(4), Padding = new Thickness(4, 1, 4, 1), Child = code };
            chip.SetResourceReference(Border.BackgroundProperty, "ChipFill");
            inlines.Add(new InlineUIContainer(chip) { BaselineAlignment = BaselineAlignment.Center });
            inlines.Add(new Run(text.Substring(at + command.Length)));
        }

        private ImageSource IconFrame(int size)
        {
            var decoder = BitmapDecoder.Create(new Uri("pack://application:,,,/assets/logo.ico"),
                BitmapCreateOptions.None, BitmapCacheOption.OnLoad);
            double scale = VisualTreeHelper.GetDpi(this).DpiScaleX;
            int wanted = (int)Math.Ceiling(size * scale);
            return decoder.Frames.Where(f => f.PixelWidth >= wanted).OrderBy(f => f.PixelWidth).FirstOrDefault()
                ?? decoder.Frames.OrderByDescending(f => f.PixelWidth).First();
        }

        private static Visibility Visible(bool visible) => visible ? Visibility.Visible : Visibility.Collapsed;

        // ---- Window events ----

        protected override void OnSourceInitialized(EventArgs e)
        {
            base.OnSourceInitialized(e);
            var source = (HwndSource)PresentationSource.FromVisual(this);
            if (Palette.HasMica)
            {
                // The Mica material shows only through a transparent surface.
                source.CompositionTarget.BackgroundColor = Colors.Transparent;
                HideNativeCaptionButtons(source.Handle);
            }

            Palette.ApplyBackdrop(source.Handle, this.dark);
            source.AddHook(this.WndProc);
        }

        /// <summary>
        /// The window manager draws its own caption buttons on a frame that covers the whole
        /// window, and they show through the transparent Mica surface beside this window's
        /// own. Without the system menu style it draws none.
        /// </summary>
        private static void HideNativeCaptionButtons(IntPtr handle)
        {
            const int GwlStyle = -16;
            const int WsSysMenu = 0x00080000;
            int style = GetWindowLong(handle, GwlStyle);
            if ((style & WsSysMenu) != 0)
            {
                SetWindowLong(handle, GwlStyle, style & ~WsSysMenu);
            }
        }

        [System.Runtime.InteropServices.DllImport("user32.dll", EntryPoint = "GetWindowLongW")]
        private static extern int GetWindowLong(IntPtr hwnd, int index);

        [System.Runtime.InteropServices.DllImport("user32.dll", EntryPoint = "SetWindowLongW")]
        private static extern int SetWindowLong(IntPtr hwnd, int index, int value);

        protected override void OnStateChanged(EventArgs e)
        {
            base.OnStateChanged(e);
            if (Palette.HasMica)
            {
                HideNativeCaptionButtons(this.Handle);
            }
        }

        protected override void OnDpiChanged(DpiScale oldDpi, DpiScale newDpi)
        {
            base.OnDpiChanged(oldDpi, newDpi);
            this.CaptionIcon.Source = IconFrame(16);
        }

        private IntPtr WndProc(IntPtr hwnd, int msg, IntPtr wParam, IntPtr lParam, ref bool handled)
        {
            // Windows says "ImmersiveColorSet" when the app theme changes.
            if (msg == WmSettingChange && lParam != IntPtr.Zero &&
                System.Runtime.InteropServices.Marshal.PtrToStringUni(lParam) == "ImmersiveColorSet")
            {
                bool nowDark = Palette.IsDark();
                if (nowDark != this.dark)
                {
                    this.dark = nowDark;
                    Palette.Apply(this, this.dark);
                }
            }

            return IntPtr.Zero;
        }

        protected override void OnActivated(EventArgs e)
        {
            base.OnActivated(e);
            this.CaptionBar.Opacity = 1;
        }

        protected override void OnDeactivated(EventArgs e)
        {
            base.OnDeactivated(e);
            // An inactive window's caption is dimmed, as Windows does.
            this.CaptionBar.Opacity = 0.6;
        }

        /// <summary>One line in the setup log for each button pressed, with the screen it was on,
        /// so a log tells which button started or stopped a run.</summary>
        private void Pressed(object sender)
        {
            var element = sender as FrameworkElement;
            var name = element == null ? "a button" : AutomationProperties.GetAutomationId(element);
            if (string.IsNullOrEmpty(name))
            {
                name = element?.Name ?? "a button";
            }

            this.app.LogWindow("pressed " + name + " on the " + this.screen + " screen");
        }

        protected override void OnClosing(CancelEventArgs e)
        {
            // The caption's close button, Alt+F4, or setup closing the window itself.
            this.app.LogWindow("the window is closing on the " + this.screen + " screen");
            base.OnClosing(e);
            if (!this.app.CanClose())
            {
                e.Cancel = true;
            }
        }

        private void OnCaptionMinimize(object sender, RoutedEventArgs e)
        {
            this.Pressed(sender);
            this.WindowState = WindowState.Minimized;
        }

        private void OnCaptionClose(object sender, RoutedEventArgs e)
        {
            this.Pressed(sender);
            this.Close();
        }

        private void OnInstall(object sender, RoutedEventArgs e)
        {
            this.Pressed(sender);
            this.app.Start(LaunchAction.Install);
        }

        private void OnRepair(object sender, RoutedEventArgs e)
        {
            this.Pressed(sender);
            this.app.Start(LaunchAction.Repair);
        }

        private void OnUninstall(object sender, RoutedEventArgs e)
        {
            this.Pressed(sender);
            this.app.Start(LaunchAction.Uninstall);
        }

        private void OnCancel(object sender, RoutedEventArgs e)
        {
            this.Pressed(sender);
            switch (this.screen)
            {
                case Screen.Progress:
                    this.app.RequestCancel();
                    break;
                default:
                    this.Close();
                    break;
            }
        }

        private void OnClose(object sender, RoutedEventArgs e)
        {
            this.Pressed(sender);
            this.Close();
        }

        private void OnRestart(object sender, RoutedEventArgs e)
        {
            this.Pressed(sender);
            this.app.AcceptRestart();
            this.Close();
        }

        private void OnOpen(object sender, RoutedEventArgs e)
        {
            this.Pressed(sender);
            this.app.OpenUbuntu();
            this.Close();
        }
    }
}
