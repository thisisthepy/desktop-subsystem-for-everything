using System.ComponentModel;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Media;
using Dsx.Settings.Core;
using Microsoft.Win32;
using Wpf.Ui.Appearance;
using Wpf.Ui.Controls;

namespace Dsx.Settings;

/// <summary>What every settings window does besides showing its pages: where it opens, its title
/// bar, its theme, the space at its pages' sides, and the memory it gives back.</summary>
public static class WindowLook
{
    /// <summary>To be called in the window's constructor, once its XAML is loaded.</summary>
    public static void Attach(FluentWindow window)
    {
        // Width and Height are the size it prefers; on a screen too small for that it opens
        // smaller, inside the work area, so its title bar can be grabbed.
        StartupPlacement.Attach(window);
        // The title bar dims while another window has the focus, as Windows' own do.
        TitleBarActivation.Attach(window);
        // The light or the dark theme Windows uses for apps, its accent colour, and their changes
        // while the app runs.
        SystemThemeWatcher.Watch(window, WindowBackdropType.Mica, true);
        var side = 0.0;
        window.SizeChanged += (_, e) => side = ApplyPageMargins(side, e.NewSize.Width);
        // Memory goes back to Windows while the window is minimised or hidden.
        WorkingSetTrim.Attach(window);
        window.Loaded += (_, _) =>
        {
            // The watcher follows changes; the theme to start with is the apps' setting, which it
            // does not read itself.
            ApplicationThemeManager.Apply(AppsUseDarkTheme() ? ApplicationTheme.Dark : ApplicationTheme.Light,
                WindowBackdropType.Mica, true);
            NameTitleBarButtons(window);
        };
    }

    /// <summary>The margins are app resources, and setting one makes every page element that uses
    /// it look it up and lay itself out again. A resize sends a size change for each step, so they
    /// are set only when the window crosses the breakpoint, not on every step.</summary>
    private static double ApplyPageMargins(double before, double width)
    {
        var side = PageMargins.Side(width);
        if (side != before)
        {
            Application.Current.Resources["PageHeaderMargin"] = new Thickness(side, 16, side, 20);
            Application.Current.Resources["PageContentMargin"] = new Thickness(side, 0, side, 24);
        }
        return side;
    }

    /// <summary>Names the title bar's buttons for screen readers: the library draws each as a
    /// glyph with no name. The maximize button says "Restore" while the window is maximized, as
    /// Windows' own does.</summary>
    private static void NameTitleBarButtons(Window window)
    {
        var buttons = Descendants<TitleBarButton>(window).ToList();
        void NameAll()
        {
            foreach (var button in buttons)
            {
                var key = button.ButtonType switch
                {
                    TitleBarButtonType.Minimize => "Minimize",
                    TitleBarButtonType.Maximize or TitleBarButtonType.Restore =>
                        window.WindowState == WindowState.Maximized ? "Restore" : "Maximize",
                    TitleBarButtonType.Close => "Close",
                    _ => null,
                };
                if (key is not null)
                {
                    AutomationProperties.SetName(button, Look.Text.Get(key));
                }
            }
        }
        NameAll();
        window.StateChanged += (_, _) => NameAll();
        var type = DependencyPropertyDescriptor.FromProperty(TitleBarButton.ButtonTypeProperty, typeof(TitleBarButton));
        foreach (var button in buttons)
        {
            type.AddValueChanged(button, (_, _) => NameAll());
        }
    }

    /// <summary>Every element of type <typeparamref name="T"/> under <paramref name="root"/>.</summary>
    internal static IEnumerable<T> Descendants<T>(DependencyObject root) where T : DependencyObject
    {
        for (var i = 0; i < VisualTreeHelper.GetChildrenCount(root); i++)
        {
            var child = VisualTreeHelper.GetChild(root, i);
            if (child is T found)
            {
                yield return found;
            }
            foreach (var deeper in Descendants<T>(child))
            {
                yield return deeper;
            }
        }
    }

    /// <summary>Whether Windows has apps use the dark theme.</summary>
    private static bool AppsUseDarkTheme()
    {
        using var key = Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        return key?.GetValue("AppsUseLightTheme") is int light && light == 0;
    }
}
