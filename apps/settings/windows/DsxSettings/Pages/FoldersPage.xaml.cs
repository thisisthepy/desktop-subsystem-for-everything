using System.Windows;
using Dsx.Settings.Core;

namespace Dsx.Settings.Pages;

/// <summary>The folders of this computer that the system sees.</summary>
public partial class FoldersPage : InstancePage
{
    public FoldersPage()
    {
        InitializeComponent();
    }

    private async void OnShareSwitched(object sender, RoutedEventArgs e)
    {
        if (RowOf<ShareRow>(sender) is { } share)
        {
            await share.SetAsync(((SettingSwitch)sender).IsChecked == true);
        }
    }

    private async void OnFolderRemoved(object sender, RoutedEventArgs e)
    {
        if (RowOf<FolderRow>(sender) is { } folder)
        {
            await folder.RemoveAsync();
        }
    }

    private async void OnFolderAdded(object sender, RoutedEventArgs e)
    {
        if (FolderPicker.Pick(Window.GetWindow(this)!) is { } folder)
        {
            await Instance.AddFolderAsync(folder);
        }
    }
}
