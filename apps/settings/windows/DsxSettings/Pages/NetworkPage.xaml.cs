using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using Dsx.Settings.Core;

namespace Dsx.Settings.Pages;

/// <summary>The ports of the system at this computer's localhost, and its names.</summary>
public partial class NetworkPage : InstancePage
{
    public NetworkPage()
    {
        InitializeComponent();
    }

    private async void OnPortSwitched(object sender, RoutedEventArgs e)
    {
        if (RowOf<PortRow>(sender) is { } port)
        {
            await port.SetOpenAsync(((SettingSwitch)sender).IsChecked == true);
        }
    }

    private async void OnHostPortLeft(object sender, KeyboardFocusChangedEventArgs e)
    {
        if (RowOf<PortRow>(sender) is { } port)
        {
            await port.SetHostPortAsync(((TextBox)sender).Text);
        }
    }

    private async void OnHostPortKey(object sender, KeyEventArgs e)
    {
        if (RowOf<PortRow>(sender) is not { } port)
        {
            return;
        }
        if (e.Key == Key.Enter)
        {
            e.Handled = true;
            await port.SetHostPortAsync(((TextBox)sender).Text);
        }
        else if (e.Key == Key.Escape)
        {
            // What was typed is given up.
            e.Handled = true;
            ((TextBox)sender).Text = port.HostPort;
        }
    }
}
