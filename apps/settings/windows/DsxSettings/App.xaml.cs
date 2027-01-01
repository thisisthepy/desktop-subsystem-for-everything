using System.Globalization;
using System.Windows;
using System.Windows.Interop;
using System.Windows.Media;
using Dsx.Settings.Core;

namespace Dsx.Settings;

public partial class App : Application
{
    private static ITextSource? _text;

    private static SettingsModel? _model;

    internal static SettingsModel Model => _model ?? throw new InvalidOperationException("the app has not started");

    internal static ITextSource Text => _text ??= new Texts(UiLanguage.Current);

    static App()
    {
        // The app draws in software, set before anything of WPF's media layer runs. Hardware
        // rendering creates a Direct3D 9 device in the graphics driver's user mode part, which
        // keeps its own heaps and a back buffer for every window: tens of MiB of private memory
        // for a window of text, switches and lists.
        RenderOptions.ProcessRenderMode = RenderMode.SoftwareOnly;
    }

    protected override void OnStartup(StartupEventArgs e)
    {
        base.OnStartup(e);
        // `--lang ko-KR` shows the app in another language than the user's display language, for
        // pictures of each language taken on one machine.
        if (Given(e.Args, "--lang") is { } name)
        {
            try
            {
                var culture = CultureInfo.GetCultureInfo(name);
                CultureInfo.DefaultThreadCurrentUICulture = culture;
                CultureInfo.CurrentUICulture = culture;
            }
            catch (CultureNotFoundException)
            {
                // Then it is the user's own.
            }
        }
        Look.Speak(this, Text, UiLanguage.Current);
        // `dsl --state <folder> settings` opens the app on that state.
        var state = Given(e.Args, "--state");
        _model = new SettingsModel(Text, Kind.All.Select(kind =>
            (kind, (ISubsystem)new SubsystemProgram(kind.Locate(AppContext.BaseDirectory), state))), new Shell());
        new MainWindow(_model).Show();
    }

    private static string? Given(string[] arguments, string name)
    {
        var at = Array.IndexOf(arguments, name);
        return at >= 0 && at + 1 < arguments.Length ? arguments[at + 1] : null;
    }
}
