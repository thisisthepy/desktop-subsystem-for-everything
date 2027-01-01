using System.Windows;
using System.Windows.Media;
using Dsx.Settings.Core;

namespace Dsx.Settings;

/// <summary>What the parts of a settings window that every app shares take from their app: its
/// words, which it gives once at its start.</summary>
public static class Look
{
    private static ITextSource? _text;

    public static ITextSource Text => _text ?? throw new InvalidOperationException("the app gave no texts at its start");

    /// <summary>Has every window speak <paramref name="language"/> with the words of
    /// <paramref name="text"/>. An app calls this once, before its first window.</summary>
    public static void Speak(Application app, ITextSource text, UiLanguage language)
    {
        _text = text;
        // Japanese and Chinese are drawn in their own UI fonts, not in Malgun Gothic's Korean
        // forms of the same characters.
        if (UiFonts.For(language) is { } fonts)
        {
            Set(app, "TextFont", new FontFamily(fonts.Text));
            Set(app, "DisplayFont", new FontFamily(fonts.Display));
            Set(app, "StrongTextFont", new FontFamily(fonts.StrongText));
            Set(app, "StrongDisplayFont", new FontFamily(fonts.StrongDisplay));
        }
        // Malgun Gothic, Microsoft YaHei UI and Microsoft JhengHei UI have no Semibold: a strong
        // font would draw Korean and Chinese titles in Bold.
        if (UiFonts.HasNoSemibold(language))
        {
            Set(app, "StrongTextFont", app.Resources["TextFont"]);
            Set(app, "StrongDisplayFont", app.Resources["DisplayFont"]);
        }
        Set(app, "ToggleOnText", text.Get("Toggle_On"));
        Set(app, "ToggleOffText", text.Get("Toggle_Off"));
        Set(app, "CloseText", text.Get("Close"));
        Set(app, "PaneToggleText", text.Get("Pane_Toggle"));
    }

    /// <summary>Gives the look's own value another one. It goes where Theme.xaml has it, whose
    /// styles look there first.</summary>
    private static void Set(Application app, string key, object value) =>
        app.Resources.MergedDictionaries.First(one => one.Contains(key))[key] = value;
}
