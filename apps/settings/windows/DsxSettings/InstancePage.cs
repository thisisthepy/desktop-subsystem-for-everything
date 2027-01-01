using System.Windows;
using System.Windows.Controls;
using Dsx.Settings.Core;

namespace Dsx.Settings;

/// <summary>A page of the system that is open.</summary>
public class InstancePage : Page
{
    protected InstancePage() => DataContext = App.Model.Open;

    protected InstanceRow Instance => (InstanceRow)DataContext;

    /// <summary>What the control that <paramref name="sender"/> is in a row of shows.</summary>
    protected static T? RowOf<T>(object sender) where T : class => (sender as FrameworkElement)?.DataContext as T;

    /// <summary>Asks the user before something that cannot be taken back.</summary>
    protected Task<bool> ConfirmAsync(string title, string message, string action) =>
        Dialogs.ConfirmAsync(Window.GetWindow(this)!, title, message, action);
}
