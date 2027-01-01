using System.Windows;

namespace Dsx.Settings.Pages;

/// <summary>How the system is, its start and its end, and what it does as it starts.</summary>
public partial class GeneralPage : InstancePage
{
    public GeneralPage()
    {
        InitializeComponent();
    }

    /// <summary>Starts one that is off, or one that runs again once the user agrees that its apps close.</summary>
    private async void OnStart(object sender, RoutedEventArgs e)
    {
        if (!Instance.IsStopped && !await ConfirmAsync(Instance.RestartQuestion, App.Text.Get("Restart_Text"), App.Text.Get("Restart")))
        {
            return;
        }
        await Instance.StartAsync();
    }

    private async void OnStop(object sender, RoutedEventArgs e) => await Instance.StopAsync();

    private async void OnMadeDefault(object sender, RoutedEventArgs e) => await Instance.MakeDefaultAsync();

    private void OnGuide(object sender, RoutedEventArgs e) =>
        GuideWindow.Open(Window.GetWindow(this)!, App.Model.GuideAgain(Instance));
}
