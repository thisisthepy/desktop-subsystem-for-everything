using System.Windows;
using System.Windows.Controls;
using Dsx.Settings.Core;
using MessageBox = Wpf.Ui.Controls.MessageBox;
using MessageBoxResult = Wpf.Ui.Controls.MessageBoxResult;

namespace Dsx.Settings;

/// <summary>Questions to the user, in a window of the app's look.</summary>
public static class Dialogs
{
    /// <summary>Asks before something is done that cannot be taken back; true for
    /// <paramref name="action"/>, false when the user cancelled or closed the question.</summary>
    public static async Task<bool> ConfirmAsync(Window owner, string title, string message, string action)
    {
        var box = new MessageBox
        {
            Title = title,
            Owner = owner,
            WindowStartupLocation = WindowStartupLocation.CenterOwner,
            Content = new TextBlock { Text = KoreanWords.Keep(message), TextWrapping = TextWrapping.Wrap },
            PrimaryButtonText = action,
            CloseButtonText = Look.Text.Get("Cancel"),
        };
        return await box.ShowDialogAsync() == MessageBoxResult.Primary;
    }
}
