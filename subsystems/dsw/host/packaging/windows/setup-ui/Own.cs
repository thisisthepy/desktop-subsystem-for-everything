namespace Dsx.Setup
{
    using System.Collections.Generic;
    using System.Windows.Media;

    /// <summary>What DSW's setup says that no other subsystem's does (dsx/setup/package.mingw).</summary>
    internal static partial class Text
    {
        public const string Title = "DSW";

        public const string Command = "dsw-kernel";

        public static readonly string Kept = @"%LOCALAPPDATA%\DSW";
    }

    /// <summary>DSW's blue in the light and the dark theme: the main button, the progress bar, the badge
    /// of a finished installation, and the links.</summary>
    internal static class Accent
    {
        internal static readonly Dictionary<string, Color> Light = new Dictionary<string, Color>
        {
            ["Accent"] = Palette.Rgb(0x1F, 0x62, 0xB8),
            ["AccentHover"] = Palette.Argb(0xE6, 0x1F, 0x62, 0xB8),
            ["AccentPressed"] = Palette.Argb(0xCC, 0x1F, 0x62, 0xB8),
            ["AccentText"] = Colors.White,
            ["AccentTextPressed"] = Palette.Argb(0xB3, 0xFF, 0xFF, 0xFF),
            ["Link"] = Palette.Rgb(0x1B, 0x56, 0xA2),
            ["LinkHover"] = Palette.Rgb(0x14, 0x42, 0x7D),
        };

        internal static readonly Dictionary<string, Color> Dark = new Dictionary<string, Color>
        {
            ["Accent"] = Palette.Rgb(0x69, 0xB4, 0xFF),
            ["AccentHover"] = Palette.Argb(0xE6, 0x69, 0xB4, 0xFF),
            ["AccentPressed"] = Palette.Argb(0xCC, 0x69, 0xB4, 0xFF),
            ["AccentText"] = Palette.Rgb(0x07, 0x1F, 0x4A),
            ["AccentTextPressed"] = Palette.Argb(0xCC, 0x07, 0x1F, 0x4A),
            ["Link"] = Palette.Rgb(0x8A, 0xC4, 0xFF),
            ["LinkHover"] = Palette.Rgb(0xB0, 0xD8, 0xFF),
        };
    }
}
