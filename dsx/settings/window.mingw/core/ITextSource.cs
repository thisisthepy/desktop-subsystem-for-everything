using System.Globalization;

namespace Dsx.Settings.Core;

/// <summary>Looks up a text in the user's language. The parts that every settings app shares ask
/// for <c>Close</c>, <c>Minimize</c>, <c>Maximize</c>, <c>Restore</c>, <c>Cancel</c>,
/// <c>Toggle_On</c>, <c>Toggle_Off</c>, <c>Pane_Toggle</c>, <c>Item_Name</c> and
/// <c>Notice</c>.</summary>
public interface ITextSource
{
    string Get(string key);

    /// <summary>The tag of the language the texts are in, such as <c>pt-BR</c>.</summary>
    string Language { get; }
}

/// <summary>The words a screen reader says where the words on screen are not enough: a switch that
/// every row repeats, and a notice bar that opens.</summary>
public static class AccessibleText
{
    /// <summary>What a control does and whose it is, such as "On, Documents".</summary>
    public static string ItemName(ITextSource text, string does, string item) =>
        string.Format(CultureInfo.CurrentCulture, text.Get("Item_Name"), does, item);

    /// <summary>What a notice bar says, as one sentence to read out: its title, then its
    /// message. Either can be empty.</summary>
    public static string Notice(ITextSource text, string? title, string? message)
    {
        title = title?.Trim() ?? "";
        message = message?.Trim() ?? "";
        if (title.Length == 0 || message.Length == 0)
        {
            return title.Length > 0 ? title : message;
        }
        return string.Format(CultureInfo.CurrentCulture, text.Get("Notice"), title, message);
    }
}
