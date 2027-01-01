using System.Reflection;
using System.Windows;
using System.Windows.Automation;

namespace Dsx.Settings;

/// <summary>A heading's level for UI Automation, so a screen reader lists the page's headings
/// and jumps between them. Set as <c>l:Heading.Level="Level1"</c>; the value names a member of
/// AutomationHeadingLevel. AutomationProperties.HeadingLevel is not in .NET Framework 4.8's
/// reference assemblies, which the apps are built against, so it is found on the framework
/// they run on and set where that framework has it.</summary>
public static class Heading
{
    // Looked up once: the framework under a running process does not change.
    private static readonly DependencyProperty? AutomationLevel =
        typeof(AutomationProperties).GetField("HeadingLevelProperty", BindingFlags.Public | BindingFlags.Static)
            ?.GetValue(null) as DependencyProperty;

    public static readonly DependencyProperty LevelProperty = DependencyProperty.RegisterAttached(
        "Level", typeof(string), typeof(Heading), new PropertyMetadata(null, OnLevelChanged));

    public static string? GetLevel(DependencyObject element) => (string?)element.GetValue(LevelProperty);

    public static void SetLevel(DependencyObject element, string? value) => element.SetValue(LevelProperty, value);

    private static void OnLevelChanged(DependencyObject element, DependencyPropertyChangedEventArgs e)
    {
        if (AutomationLevel is null || !AutomationLevel.PropertyType.IsEnum)
        {
            return;
        }
        if (e.NewValue is string level && level.Length > 0)
        {
            element.SetValue(AutomationLevel, Enum.Parse(AutomationLevel.PropertyType, level));
        }
        else
        {
            element.ClearValue(AutomationLevel);
        }
    }
}
