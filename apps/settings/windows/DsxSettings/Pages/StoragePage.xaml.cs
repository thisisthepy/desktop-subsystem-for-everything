using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using Microsoft.Win32;
using Dsx.Settings.Core;

namespace Dsx.Settings.Pages;

/// <summary>Where the files of the system are, how much they take, and the most they may.</summary>
public partial class StoragePage : InstancePage
{
    public StoragePage()
    {
        InitializeComponent();
        Loaded += (_, _) => Instance.Usage.Seen(true);
        Unloaded += (_, _) => Instance.Usage.Seen(false);
    }

    private async void OnRefresh(object sender, RoutedEventArgs e) => await Instance.Usage.AskAsync();

    private async void OnDetach(object sender, RoutedEventArgs e)
    {
        if (RowOf<AttachedDiskRow>(sender) is { } disk)
        {
            await disk.DetachAsync();
        }
    }

    private async void OnMove(object sender, RoutedEventArgs e)
    {
        if (FolderPicker.Pick(Window.GetWindow(this)!) is { } folder
            && await ConfirmAsync(App.Text.Get("Move_Title"), Instance.MoveQuestion(folder), App.Text.Get("Storage_Move")))
        {
            await Instance.MoveAsync(folder);
        }
    }

    private async void OnLimitLeft(object sender, KeyboardFocusChangedEventArgs e) =>
        await Instance.SetLimitAsync(((TextBox)sender).Text);

    private async void OnLimitKey(object sender, KeyEventArgs e)
    {
        if (e.Key == Key.Enter)
        {
            e.Handled = true;
            await Instance.SetLimitAsync(((TextBox)sender).Text);
        }
        else if (e.Key == Key.Escape)
        {
            // What was typed is given up.
            e.Handled = true;
            ((TextBox)sender).Text = Instance.Limit;
        }
    }

    private async void OnBackUp(object sender, RoutedEventArgs e)
    {
        // A file that is there already is never written over, so the window does not ask about it.
        var dialog = new SaveFileDialog
        {
            Title = App.Text.Get("Backup_Title"),
            FileName = Instance.BackupName,
            Filter = "tar.gz|*.tar.gz|tar.xz|*.tar.xz|tar|*.tar",
            OverwritePrompt = false,
        };
        if (dialog.ShowDialog(Window.GetWindow(this)) != true)
        {
            return;
        }
        if (!Instance.IsStopped
            && !await ConfirmAsync(App.Text.Get("Backup_Title"), App.Text.Get("Backup_Stops"), App.Text.Get("Backup_Do")))
        {
            return;
        }
        await Instance.BackUpAsync(dialog.FileName);
    }
}
