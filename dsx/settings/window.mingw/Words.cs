using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Dsx.Settings.Core;

namespace Dsx.Settings;

/// <summary>
/// Shows a text that wraps with its Korean words kept whole, and keeps the text itself plain.
/// <c>l:Words.Text="{Binding Description}"</c> on a TextBlock sets what it draws to
/// <see cref="KoreanWords.Keep"/> of the value, and its accessible name to the value as it is,
/// so a screen reader, UI Automation and anything that reads the name get no word joiners.
/// The strings in the tables and the view models stay plain; the joiners exist only in what
/// the TextBlock draws.
/// </summary>
public static class Words
{
    public static readonly DependencyProperty TextProperty = DependencyProperty.RegisterAttached(
        "Text", typeof(string), typeof(Words), new PropertyMetadata(null, OnTextChanged));

    public static string? GetText(DependencyObject element) => (string?)element.GetValue(TextProperty);

    public static void SetText(DependencyObject element, string? value) => element.SetValue(TextProperty, value);

    private static void OnTextChanged(DependencyObject d, DependencyPropertyChangedEventArgs e)
    {
        if (d is TextBlock block)
        {
            Show(block, (string?)e.NewValue);
        }
    }

    /// <summary>Draws <paramref name="text"/> in <paramref name="block"/> with Korean words kept
    /// whole, and names the block with the plain text.</summary>
    public static void Show(TextBlock block, string? text)
    {
        var plain = text ?? "";
        block.Text = KoreanWords.Keep(plain);
        AutomationProperties.SetName(block, plain);
    }
}
