using System.ComponentModel;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Threading;
using Dsx.Settings.Core;
using Wpf.Ui.Appearance;
using Wpf.Ui.Controls;
using TextBlock = System.Windows.Controls.TextBlock;

namespace Dsx.Settings;

/// <summary>Shows a <see cref="SetupGuide"/> over the settings window, and the one that follows it. Closing it
/// leaves what is being done to go on.</summary>
public partial class GuideWindow : FluentWindow
{
    private SetupGuide _guide;
    private GuideStep? _drawn;

    private GuideWindow(Window owner, SetupGuide guide)
    {
        _guide = guide;
        DataContext = guide;
        InitializeComponent();
        Owner = owner;
        TitleBarActivation.Attach(this);
        SystemThemeWatcher.Watch(this, WindowBackdropType.Mica, true);
        guide.PropertyChanged += OnChanged;
        Loaded += (_, _) => Draw();
        Closed += (_, _) =>
        {
            _guide.PropertyChanged -= OnChanged;
            _guide.Leave();
        };
    }

    /// <summary>Opens <paramref name="guide"/>, unless one is open there already.</summary>
    public static void Open(Window owner, SetupGuide guide)
    {
        if (owner.OwnedWindows.OfType<GuideWindow>().FirstOrDefault() is { } open)
        {
            open.Activate();
            return;
        }
        new GuideWindow(owner, guide).ShowDialog();
    }

    private void OnChanged(object? sender, PropertyChangedEventArgs e) => Draw();

    /// <summary>What a step asks for is drawn once as it opens, so that the keyboard's focus stays while a
    /// choice changes.</summary>
    private void Draw()
    {
        if (_drawn == _guide.Current)
        {
            return;
        }
        _drawn = _guide.Current;
        Scroller.ScrollToTop();
        Choices.ItemsSource = _drawn.Choices.Select(Choice).ToList();
        Fields.ItemsSource = _drawn.Fields.Select(Field).ToList();
        // The page changed under whoever does not see it; and the first thing to answer has the focus.
        Announce.Say(this, AccessibleText.Notice(Look.Text, _drawn.Title, _drawn.Text));
        Dispatcher.BeginInvoke(() =>
        {
            var first = WindowLook.Descendants<Control>(Fields).Concat(WindowLook.Descendants<Control>(Choices))
                .FirstOrDefault(control => control.Focusable && control.IsTabStop && control.IsVisible);
            (first ?? NextButton).Focus();
        }, DispatcherPriority.Input);
    }

    private UIElement Choice(GuideChoice choice)
    {
        var step = _guide.Current;
        var title = new TextBlock { Style = (Style)FindResource("CardTitle") };
        Words.Show(title, choice.Title);
        var head = new StackPanel { Orientation = Orientation.Horizontal };
        head.Children.Add(title);
        if (choice.IsRecommended)
        {
            var mark = new TextBlock { Style = (Style)FindResource("CardDescription"), Margin = new Thickness(8, 2, 0, 0) };
            Words.Show(mark, Look.Text.Get("Guide_Recommended"));
            head.Children.Add(mark);
        }
        var words = new StackPanel { Margin = new Thickness(4, 0, 0, 0) };
        words.Children.Add(head);
        if (choice.HasText)
        {
            var text = new TextBlock { Style = (Style)FindResource("CardDescription") };
            Words.Show(text, choice.Text);
            words.Children.Add(text);
        }
        var folder = new TextBlock { Style = (Style)FindResource("CardDescription"), Visibility = Visibility.Collapsed };
        words.Children.Add(folder);

        System.Windows.Controls.Primitives.ToggleButton button = step.IsSingle
            ? new SettingRadioButton { GroupName = "Guide" }
            : new SettingCheckBox();
        button.Content = words;
        button.IsChecked = choice.IsChosen;
        button.VerticalContentAlignment = VerticalAlignment.Top;
        AutomationProperties.SetName(button, choice.IsRecommended
            ? AccessibleText.ItemName(Look.Text, choice.Title, Look.Text.Get("Guide_Recommended"))
            : choice.Title);
        AutomationProperties.SetHelpText(button, choice.Text);
        void Show()
        {
            button.IsChecked = choice.IsChosen;
            folder.Text = choice.Folder ?? "";
            folder.Visibility = choice.HasFolder && choice.IsChosen ? Visibility.Visible : Visibility.Collapsed;
        }
        button.Click += (_, _) =>
        {
            step.Choose(choice, button.IsChecked == true);
            if (choice.TakesFolder && FolderPicker.Pick(this) is { } picked)
            {
                choice.Take(picked);
            }
            Show();
        };
        choice.PropertyChanged += (_, _) => Show();
        Show();
        return new Border
        {
            Padding = new Thickness(12, 10, 12, 10),
            Margin = new Thickness(0, 0, 0, 4),
            CornerRadius = (CornerRadius)FindResource("CardCornerRadius"),
            BorderThickness = new Thickness(1),
            Child = button,
            Style = CardStyle,
        };
    }

    private UIElement Field(GuideField field)
    {
        var label = new TextBlock { Style = (Style)FindResource("CardTitle"), Margin = new Thickness(0, 0, 0, 4) };
        Words.Show(label, field.Title);
        Control box;
        if (field.IsSecret)
        {
            var secret = new System.Windows.Controls.PasswordBox { Password = field.Value };
            secret.PasswordChanged += (_, _) => field.Value = secret.Password;
            box = secret;
        }
        else
        {
            var plain = new Wpf.Ui.Controls.TextBox { Text = field.Value, ClearButtonEnabled = false };
            plain.TextChanged += (_, _) => field.Value = plain.Text;
            box = plain;
        }
        box.HorizontalAlignment = HorizontalAlignment.Left;
        box.Width = 280;
        AutomationProperties.SetName(box, field.Title);
        var both = new StackPanel { Margin = new Thickness(0, 0, 0, 12) };
        both.Children.Add(label);
        both.Children.Add(box);
        return both;
    }

    /// <summary>The colours of a card, which follow the theme.</summary>
    private static Style CardStyle
    {
        get
        {
            var style = new Style(typeof(Border));
            style.Setters.Add(new Setter(Border.BackgroundProperty, new DynamicResourceExtension("CardBackgroundFillColorDefaultBrush")));
            style.Setters.Add(new Setter(Border.BorderBrushProperty, new DynamicResourceExtension("CardStrokeColorDefaultBrush")));
            return style;
        }
    }

    private void OnStep(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement { DataContext: SetupGuide.Entry entry })
        {
            _guide.Open(entry.Step);
        }
    }

    private void OnBack(object sender, RoutedEventArgs e) => _guide.Back();

    private void OnLeave(object sender, RoutedEventArgs e) => Close();

    private async void OnNext(object sender, RoutedEventArgs e)
    {
        var guide = _guide;
        await guide.NextAsync();
        if (!guide.IsDone || guide != _guide || !IsLoaded)
        {
            return;
        }
        if (guide.Following?.Invoke() is { } next)
        {
            guide.PropertyChanged -= OnChanged;
            _guide = next;
            _drawn = null;
            DataContext = next;
            next.PropertyChanged += OnChanged;
            Draw();
        }
        else if (guide.Tasks.Count == 0)
        {
            Close();
        }
    }
}
