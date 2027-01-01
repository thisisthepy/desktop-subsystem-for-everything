using System.Windows;

namespace Dsx.Settings.Pages;

/// <summary>The version of what runs the system, and its update.</summary>
public partial class UpdatesPage : InstancePage
{
    public UpdatesPage()
    {
        InitializeComponent();
    }

    private async void OnUpdate(object sender, RoutedEventArgs e)
    {
        await Instance.Update.PressAsync();
        // The focus stays where it was, so a screen reader is told.
        Announce.Say(this, Instance.Update.Description);
    }
}
