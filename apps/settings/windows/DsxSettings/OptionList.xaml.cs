using System.Collections;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using Dsx.Settings.Core;

namespace Dsx.Settings;

/// <summary>Settings of a system, as a page shows some of them.</summary>
public partial class OptionList : UserControl
{
    public static readonly DependencyProperty RowsProperty = DependencyProperty.Register(
        nameof(Rows), typeof(IEnumerable), typeof(OptionList));

    public OptionList() => InitializeComponent();

    public IEnumerable? Rows
    {
        get => (IEnumerable?)GetValue(RowsProperty);
        set => SetValue(RowsProperty, value);
    }

    private static OptionRow? RowOf(object sender) => (sender as FrameworkElement)?.DataContext as OptionRow;

    private async void OnOptionSwitched(object sender, RoutedEventArgs e)
    {
        if (RowOf(sender) is { } option)
        {
            await option.SetOnAsync(((SettingSwitch)sender).IsChecked == true);
        }
    }

    private async void OnUserSetUp(object sender, RoutedEventArgs e)
    {
        if (RowOf(sender) is { } option)
        {
            await option.SetUpUserAsync();
        }
    }

    private async void OnOptionLeft(object sender, KeyboardFocusChangedEventArgs e)
    {
        if (RowOf(sender) is { } option)
        {
            await option.SetTextAsync(((TextBox)sender).Text);
        }
    }

    private async void OnOptionKey(object sender, KeyEventArgs e)
    {
        if (RowOf(sender) is not { } option)
        {
            return;
        }
        if (e.Key == Key.Enter)
        {
            e.Handled = true;
            await option.SetTextAsync(((TextBox)sender).Text);
        }
        else if (e.Key == Key.Escape)
        {
            // What was typed is given up.
            e.Handled = true;
            ((TextBox)sender).Text = option.Text;
        }
    }
}
