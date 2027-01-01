using System.ComponentModel;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Threading;
using Dsx.Settings.Core;
using Dsx.Settings.Pages;

namespace Dsx.Settings;

/// <summary>The settings of one system. It is made anew for each that is opened, so that nothing of the one
/// before stays, on screen or in memory.</summary>
public partial class InstanceView : UserControl
{
    private readonly InstanceRow _instance;

    public InstanceView(InstanceRow instance)
    {
        _instance = instance;
        DataContext = instance;
        InitializeComponent();
        ShowItems();
        Navigation.Navigated += (_, _) =>
        {
            if (Window.GetWindow(this) is { } window)
            {
                WorkingSetTrim.PageLeft(window);
            }
        };
        Loaded += (_, _) =>
        {
            _instance.PropertyChanged += OnChanged;
            Navigation.Navigate(typeof(GeneralPage));
            PaneKeys.Attach(Navigation);
            // The entry that had the focus is gone from the screen.
            Dispatcher.BeginInvoke(() => BackButton.Focus(), DispatcherPriority.Input);
        };
        Unloaded += (_, _) => _instance.PropertyChanged -= OnChanged;
    }

    private void OnChanged(object? sender, PropertyChangedEventArgs e) => ShowItems();

    /// <summary>A page that has nothing for this system is not offered.</summary>
    private void ShowItems()
    {
        DesktopsItem.Visibility = _instance.HasDesktops ? Visibility.Visible : Visibility.Collapsed;
        FeaturesItem.Visibility = _instance.HasFeaturesPage ? Visibility.Visible : Visibility.Collapsed;
    }

    private void OnBack(object sender, RoutedEventArgs e) => App.Model.Back();
}
