namespace Dsx.Setup
{
    using System.Collections.Generic;
    using System.Windows.Media;

    /// <summary>What DSG's setup says that no other subsystem's does (dsx/setup/package.mingw).</summary>
    internal static partial class Text
    {
        public const string Title = "DSG";

        public const string Command = "dsg-kernel";

        /// <summary>DSG keeps nothing of a user yet.</summary>
        public static readonly string Kept = null;
    }

    /// <summary>DSG's green in the light and the dark theme: the main button, the progress bar, the badge
    /// of a finished installation, and the links.</summary>
    internal static class Accent
    {
        internal static readonly Dictionary<string, Color> Light = new Dictionary<string, Color>
        {
            ["Accent"] = Palette.Rgb(0x0E, 0x75, 0x6C),
            ["AccentHover"] = Palette.Argb(0xE6, 0x0E, 0x75, 0x6C),
            ["AccentPressed"] = Palette.Argb(0xCC, 0x0E, 0x75, 0x6C),
            ["AccentText"] = Colors.White,
            ["AccentTextPressed"] = Palette.Argb(0xB3, 0xFF, 0xFF, 0xFF),
            ["Link"] = Palette.Rgb(0x0B, 0x66, 0x5E),
            ["LinkHover"] = Palette.Rgb(0x08, 0x4E, 0x48),
        };

        internal static readonly Dictionary<string, Color> Dark = new Dictionary<string, Color>
        {
            ["Accent"] = Palette.Rgb(0x4E, 0xE6, 0xD2),
            ["AccentHover"] = Palette.Argb(0xE6, 0x4E, 0xE6, 0xD2),
            ["AccentPressed"] = Palette.Argb(0xCC, 0x4E, 0xE6, 0xD2),
            ["AccentText"] = Palette.Rgb(0x04, 0x36, 0x3A),
            ["AccentTextPressed"] = Palette.Argb(0xCC, 0x04, 0x36, 0x3A),
            ["Link"] = Palette.Rgb(0x6E, 0xEB, 0xDB),
            ["LinkHover"] = Palette.Rgb(0x9A, 0xF2, 0xE6),
        };
    }
}
