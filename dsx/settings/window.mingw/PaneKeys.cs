using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Threading;
using Wpf.Ui.Controls;

namespace Dsx.Settings;

/// <summary>Has the keyboard and the wheel reach every item of a navigation pane. The library's
/// items take no keyboard focus, so Tab and the arrow keys skipped the pane, and the pane's scroll
/// viewer scrolls by item and lets the items swallow the wheel, so a short window left the last
/// items out of reach.</summary>
public static class PaneKeys
{
    /// <summary>To be called once the view is loaded.</summary>
    public static void Attach(NavigationView navigation)
    {
        // Each item takes the focus, and Enter or Space opens its page.
        foreach (var item in navigation.MenuItems.OfType<NavigationViewItem>()
                     .Concat(navigation.FooterMenuItems.OfType<NavigationViewItem>()))
        {
            item.Focusable = true;
            item.IsTabStop = true;
            item.KeyDown += (_, e) =>
            {
                if ((e.Key == Key.Enter || e.Key == Key.Space) && item.TargetPageType is { } page)
                {
                    navigation.Navigate(page);
                    e.Handled = true;
                }
            };
        }
        navigation.ApplyTemplate();
        if (navigation.Template?.FindName("PaneGrid", navigation) is not FrameworkElement pane
            || WindowLook.Descendants<ScrollViewer>(pane).FirstOrDefault() is not { } scroller)
        {
            return;
        }
        scroller.CanContentScroll = false;
        scroller.VerticalScrollBarVisibility = ScrollBarVisibility.Auto;
        scroller.HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled;
        // The focus can land on an item or on a part inside it; the whole item comes into view,
        // once the layout has placed it.
        navigation.AddHandler(Keyboard.GotKeyboardFocusEvent, new KeyboardFocusChangedEventHandler((_, e) =>
        {
            if (e.NewFocus is not DependencyObject focused || !scroller.IsAncestorOf(focused))
            {
                return;
            }
            var item = focused;
            while (item is not null and not NavigationViewItem)
            {
                item = VisualTreeHelper.GetParent(item);
            }
            if ((item ?? focused) is FrameworkElement shown)
            {
                navigation.Dispatcher.BeginInvoke(() => ScrollIntoView(scroller, shown), DispatcherPriority.Loaded);
            }
        }), true);
    }

    /// <summary>Scrolls <paramref name="scroller"/> just enough to show all of
    /// <paramref name="element"/>.</summary>
    private static void ScrollIntoView(ScrollViewer scroller, FrameworkElement element)
    {
        var top = element.TransformToAncestor(scroller).Transform(new Point(0, 0)).Y;
        var bottom = top + element.ActualHeight;
        if (top < 0)
        {
            scroller.ScrollToVerticalOffset(scroller.VerticalOffset + top);
        }
        else if (bottom > scroller.ViewportHeight)
        {
            scroller.ScrollToVerticalOffset(scroller.VerticalOffset + bottom - scroller.ViewportHeight);
        }
    }
}
