using System.Windows;
using System.Windows.Controls;
using Dsx.Settings.Core;

namespace Dsx.Settings;

/// <summary>The list of the installed systems, and what can be installed.</summary>
public partial class InstancesView : UserControl
{
    public InstancesView() => InitializeComponent();

    private static T? RowOf<T>(object sender) where T : class => (sender as FrameworkElement)?.DataContext as T;

    private void OnOpen(object sender, RoutedEventArgs e)
    {
        if (RowOf<InstanceRow>(sender) is { } instance && Window.GetWindow(this) is MainWindow window)
        {
            window.Open(instance);
        }
    }

    private async void OnRemove(object sender, RoutedEventArgs e)
    {
        if (RowOf<InstanceRow>(sender) is { } instance && await Dialogs.ConfirmAsync(Window.GetWindow(this)!,
                instance.RemoveQuestion, App.Text.Get("Remove_Text"), App.Text.Get("Remove_Do")))
        {
            await instance.RemoveAsync();
        }
    }

    private void OnInstall(object sender, RoutedEventArgs e)
    {
        if (App.Model.NewSystem() is { } guide)
        {
            GuideWindow.Open(Window.GetWindow(this)!, guide);
        }
    }

    private void OnGuide(object sender, RoutedEventArgs e) => GuideWindow.Open(Window.GetWindow(this)!, App.Model.GuideAgain());

    private void OnCancel(object sender, RoutedEventArgs e) => RowOf<InstallRow>(sender)?.Cancel();

    private void OnForget(object sender, RoutedEventArgs e) => RowOf<InstallRow>(sender)?.Forget();

    private async void OnAgain(object sender, RoutedEventArgs e)
    {
        if (RowOf<InstallRow>(sender) is { } offer)
        {
            await offer.AgainAsync();
        }
    }

    private void OnKernel(object sender, RoutedEventArgs e) => RowOf<KernelRow>(sender)?.Press();

    private async void OnUpdate(object sender, RoutedEventArgs e)
    {
        if (RowOf<UpdateRow>(sender) is { } update)
        {
            await update.PressAsync();
            // The focus stays where it was, so a screen reader is told.
            Announce.Say(this, update.Description);
        }
    }
}
