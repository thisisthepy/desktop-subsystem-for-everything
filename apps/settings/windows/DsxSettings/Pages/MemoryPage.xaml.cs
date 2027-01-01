using System.Windows;
using Dsx.Settings.Core;

namespace Dsx.Settings.Pages;

/// <summary>How much of this computer's memory the system uses.</summary>
public partial class MemoryPage : InstancePage
{
    public MemoryPage()
    {
        InitializeComponent();
        Loaded += (_, _) => Instance.Usage.Seen(true);
        Unloaded += (_, _) => Instance.Usage.Seen(false);
    }

    private async void OnRefresh(object sender, RoutedEventArgs e) => await Instance.Usage.AskAsync();
}
