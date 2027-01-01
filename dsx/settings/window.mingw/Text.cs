using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Markup;
using Dsx.Settings.Core;

namespace Dsx.Settings;

/// <summary>A text in the user's language, in XAML: <c>{l:Text List_Title}</c>.</summary>
[MarkupExtensionReturnType(typeof(string))]
public sealed class TextExtension : MarkupExtension
{
    public TextExtension()
    {
    }

    public TextExtension(string key)
    {
        Key = key;
    }

    [ConstructorArgument("key")]
    public string Key { get; set; } = "";

    public override object ProvideValue(IServiceProvider serviceProvider)
    {
        var text = Look.Text.Get(Key);
        // What a TextBlock draws keeps Korean words whole when it wraps; its accessible name, and
        // every other use of the text, gets the plain text.
        if (serviceProvider.GetService(typeof(IProvideValueTarget)) is IProvideValueTarget
            {
                TargetObject: TextBlock block,
                TargetProperty: DependencyProperty property,
            }
            && property == TextBlock.TextProperty)
        {
            if (string.IsNullOrEmpty(AutomationProperties.GetName(block)))
            {
                AutomationProperties.SetName(block, text);
            }
            return KoreanWords.Keep(text);
        }
        return text;
    }
}
