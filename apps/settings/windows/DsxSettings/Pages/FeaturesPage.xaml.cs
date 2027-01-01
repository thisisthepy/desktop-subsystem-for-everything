using System.Windows;
using Dsx.Settings.Core;

namespace Dsx.Settings.Pages;

/// <summary>What the system comes with, which is on this computer as far as it is used.</summary>
public partial class FeaturesPage : InstancePage
{
    public FeaturesPage()
    {
        InitializeComponent();
    }

    private FeatureList Features => Instance.Features;

    private async void OnFeatureAdded(object sender, RoutedEventArgs e)
    {
        if (RowOf<FeatureRow>(sender) is { } feature)
        {
            await feature.AddAsync();
        }
    }

    private async void OnFeatureRemoved(object sender, RoutedEventArgs e)
    {
        if (RowOf<FeatureRow>(sender) is { } feature)
        {
            await feature.RemoveAsync();
        }
    }

    private async void OnOfflineSwitched(object sender, RoutedEventArgs e) =>
        await Features.SetOfflineAsync(((SettingSwitch)sender).IsChecked == true);

    private async void OnUnchosenRemoved(object sender, RoutedEventArgs e) => await Features.RemoveUnchosenAsync();

    private void OnMoreFeatures(object sender, RoutedEventArgs e) => Features.ShowMore();
}
