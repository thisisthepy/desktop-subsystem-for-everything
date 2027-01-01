using System.ComponentModel;
using System.Windows;
using System.Windows.Input;
using Dsx.Settings.Core;
using Wpf.Ui.Controls;

namespace Dsx.Settings;

/// <summary>The app's one window: the installed systems, and the settings of the one that is open.</summary>
public partial class MainWindow : FluentWindow
{
    private readonly SettingsModel _model;
    private InstanceRow? _shown;

    public MainWindow(SettingsModel model)
    {
        _model = model;
        DataContext = model;
        InitializeComponent();
        WindowLook.Attach(this);
        Loaded += (_, _) => _model.Follow();
        // A subsystem's program that ended, as an update ends it, is started again when the user
        // comes back to the window.
        Activated += (_, _) =>
        {
            if (IsLoaded)
            {
                _model.Follow();
            }
        };
        StateChanged += (_, _) =>
        {
            if (WindowState == WindowState.Minimized)
            {
                _model.Rest();
            }
            else
            {
                _model.Follow();
            }
        };
        _model.PropertyChanged += OnChanged;
        Closed += (_, _) =>
        {
            _model.PropertyChanged -= OnChanged;
            _model.Rest();
        };
        KeyDown += OnKey;
    }

    /// <summary>Opens the settings of <paramref name="instance"/>, and its first settings with them the first
    /// time.</summary>
    internal void Open(InstanceRow instance)
    {
        _model.Show(instance);
        if (_model.FirstGuide(instance) is { } guide)
        {
            GuideWindow.Open(this, guide);
        }
    }

    private void OnChanged(object? sender, PropertyChangedEventArgs e)
    {
        if (_shown != _model.Open)
        {
            _shown = _model.Open;
            Pages.Content = _shown is null ? null : new InstanceView(_shown);
            WorkingSetTrim.PageLeft(this);
        }
        // Whoever has no system yet is shown what there is, once.
        if (IsLoaded && _model.FirstGuide() is { } guide)
        {
            Dispatcher.BeginInvoke(() => GuideWindow.Open(this, guide));
        }
    }

    /// <summary>Alt and the left arrow, or the keyboard's own Back key, goes back to the list.</summary>
    private void OnKey(object sender, KeyEventArgs e)
    {
        if (_model.IsInstance && (e.Key == Key.BrowserBack
                || (e.Key == Key.System && e.SystemKey == Key.Left && Keyboard.Modifiers == ModifierKeys.Alt)))
        {
            _model.Back();
            e.Handled = true;
        }
    }
}
