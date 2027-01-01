using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;
using Dsx.Settings.Core;

namespace Dsx.Settings;

/// <summary>
/// Touch panning and proportional wheel scrolling for every scroll viewer under a window.
/// Set <c>SmoothScroll.IsEnabled="True"</c> on the window: the value is inherited, so each
/// viewer inside it, including those a page or a control template creates later, takes part.
///
/// Touch: <c>PanningMode</c> is set (WPF's default is none, so a drag did nothing), with the
/// framework's inertia, and the boundary feedback is handled so the window does not bounce when
/// a pan reaches the end.
///
/// Wheel: the viewer under the pointer that can move in the wheel's direction scrolls by the
/// message's delta (<see cref="WheelScroll"/>). The message tunnels from the outer viewer in,
/// so each viewer takes it only when it is that target; an inner viewer at its end therefore
/// leaves it to the outer one. WM_MOUSEHWHEEL, which WPF never raises, is read from the
/// window's message loop for viewers that scroll sideways.
///
/// A viewer that counts items, not DIPs, keeps WPF's own wheel handling.
/// </summary>
public static class SmoothScroll
{
    private const int WmMouseHWheel = 0x020E;

    public static readonly DependencyProperty IsEnabledProperty = DependencyProperty.RegisterAttached(
        "IsEnabled", typeof(bool), typeof(SmoothScroll),
        new FrameworkPropertyMetadata(false, FrameworkPropertyMetadataOptions.Inherits, OnIsEnabledChanged));

    public static bool GetIsEnabled(DependencyObject element) => (bool)element.GetValue(IsEnabledProperty);

    public static void SetIsEnabled(DependencyObject element, bool value) => element.SetValue(IsEnabledProperty, value);

    static SmoothScroll()
    {
        EventManager.RegisterClassHandler(typeof(ScrollViewer), UIElement.PreviewMouseWheelEvent,
            new MouseWheelEventHandler(OnPreviewMouseWheel));
        EventManager.RegisterClassHandler(typeof(ScrollViewer), UIElement.ManipulationBoundaryFeedbackEvent,
            new EventHandler<ManipulationBoundaryFeedbackEventArgs>(OnBoundaryFeedback));
    }

    private static void OnIsEnabledChanged(DependencyObject d, DependencyPropertyChangedEventArgs e)
    {
        if (d is ScrollViewer viewer)
        {
            // The scrollbar visibility is set by the time the viewer is in a tree, and a
            // viewer that never scrolls sideways pans only up and down.
            viewer.PanningMode = (bool)e.NewValue ? PanningFor(viewer) : PanningMode.None;
            if ((bool)e.NewValue)
            {
                viewer.Loaded -= OnViewerLoaded;
                viewer.Loaded += OnViewerLoaded;
            }
        }
        else if (d is Window window && (bool)e.NewValue)
        {
            if (PresentationSource.FromVisual(window) is HwndSource source)
            {
                source.AddHook(HorizontalWheelHook);
            }
            else
            {
                window.SourceInitialized += (_, _) =>
                {
                    if (PresentationSource.FromVisual(window) is HwndSource created)
                    {
                        created.AddHook(HorizontalWheelHook);
                    }
                };
            }
        }
    }

    private static void OnViewerLoaded(object sender, RoutedEventArgs e)
    {
        var viewer = (ScrollViewer)sender;
        if (GetIsEnabled(viewer))
        {
            viewer.PanningMode = PanningFor(viewer);
        }
    }

    private static PanningMode PanningFor(ScrollViewer viewer)
    {
        var sideways = viewer.HorizontalScrollBarVisibility != ScrollBarVisibility.Disabled;
        var vertical = viewer.VerticalScrollBarVisibility != ScrollBarVisibility.Disabled;
        if (sideways && vertical)
        {
            return PanningMode.Both;
        }
        return sideways ? PanningMode.HorizontalOnly : PanningMode.VerticalOnly;
    }

    /// <summary>A pan that reaches the end of the content is not passed on: the library would
    /// bounce the whole window.</summary>
    private static void OnBoundaryFeedback(object sender, ManipulationBoundaryFeedbackEventArgs e)
    {
        if (sender is ScrollViewer viewer && GetIsEnabled(viewer))
        {
            e.Handled = true;
        }
    }

    private static void OnPreviewMouseWheel(object sender, MouseWheelEventArgs e)
    {
        if (e.Handled || sender is not ScrollViewer viewer || !GetIsEnabled(viewer)
            || e.OriginalSource is not DependencyObject origin)
        {
            return;
        }
        var target = Target(origin, e.Delta, horizontal: false);
        if (!ReferenceEquals(target, viewer) || !CountsInDips(viewer))
        {
            return;
        }
        viewer.ScrollToVerticalOffset(WheelScroll.Apply(viewer.VerticalOffset, viewer.ScrollableHeight, e.Delta));
        e.Handled = true;
    }

    private static IntPtr HorizontalWheelHook(IntPtr hwnd, int msg, IntPtr wParam, IntPtr lParam, ref bool handled)
    {
        if (msg != WmMouseHWheel || Mouse.DirectlyOver is not DependencyObject origin)
        {
            return IntPtr.Zero;
        }
        // Positive is to the right; WheelScroll takes the Windows convention of positive up
        // or left, so the sign turns over.
        var delta = -(short)(((long)wParam >> 16) & 0xFFFF);
        if (Target(origin, delta, horizontal: true) is { } viewer && CountsInDips(viewer))
        {
            viewer.ScrollToHorizontalOffset(WheelScroll.Apply(viewer.HorizontalOffset, viewer.ScrollableWidth, delta));
            handled = true;
        }
        return IntPtr.Zero;
    }

    /// <summary>The innermost enabled viewer above <paramref name="origin"/> that can move in
    /// the direction of <paramref name="delta"/>; null when none can, or when a viewer that
    /// is not ours would move first and so keeps the message.</summary>
    private static ScrollViewer? Target(DependencyObject origin, int delta, bool horizontal)
    {
        for (var node = origin; node is not null; node = Parent(node))
        {
            if (node is not ScrollViewer viewer)
            {
                continue;
            }
            var can = horizontal
                ? WheelScroll.CanMove(viewer.HorizontalOffset, viewer.ScrollableWidth, delta)
                : WheelScroll.CanMove(viewer.VerticalOffset, viewer.ScrollableHeight, delta);
            if (!GetIsEnabled(viewer))
            {
                if (can)
                {
                    return null;
                }
                continue;
            }
            if (can)
            {
                return viewer;
            }
        }
        return null;
    }

    private static DependencyObject? Parent(DependencyObject node)
    {
        if (node is Visual or System.Windows.Media.Media3D.Visual3D)
        {
            return VisualTreeHelper.GetParent(node) ?? LogicalTreeHelper.GetParent(node);
        }
        return LogicalTreeHelper.GetParent(node);
    }

    /// <summary>Whether the viewer's offsets are DIPs. A list that scrolls by item has offsets
    /// in items, and a DIP distance would throw it far.</summary>
    private static bool CountsInDips(ScrollViewer viewer)
    {
        if (!viewer.CanContentScroll)
        {
            return true;
        }
        return viewer.TemplatedParent is DependencyObject owner
            && VirtualizingPanel.GetScrollUnit(owner) == ScrollUnit.Pixel;
    }
}
