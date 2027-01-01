using System.Windows;
using Dsx.Settings.Core;

namespace Dsx.Settings.Pages;

/// <summary>The desktops that the system has and can have.</summary>
public partial class DesktopsPage : InstancePage
{
    public DesktopsPage()
    {
        InitializeComponent();
    }

    private async void OnDesktopAdded(object sender, RoutedEventArgs e)
    {
        if (RowOf<DesktopRow>(sender) is { } desktop)
        {
            await desktop.AddAsync();
        }
    }

    private async void OnDesktopRemoved(object sender, RoutedEventArgs e)
    {
        if (RowOf<DesktopRow>(sender) is { } desktop)
        {
            await desktop.RemoveAsync();
        }
    }
}
