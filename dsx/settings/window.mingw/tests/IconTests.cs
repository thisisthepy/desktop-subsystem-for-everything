using System.Globalization;
using System.IO;
using System.Text.RegularExpressions;
using System.Windows.Media;
using Xunit;

namespace Dsx.Settings.Shared.Tests;

/// <summary>
/// The icons come from a font inside the app, so no Windows version lacks one. WPF UI cuts the number
/// of a character to 16 bits, though, so a name whose character is above U+FFFF draws another one.
/// </summary>
public class IconTests
{
    private static readonly string Icons = Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "Icons");

    private static IEnumerable<string> Named()
    {
        var assembly = typeof(IconTests).Assembly;
        foreach (var page in assembly.GetManifestResourceNames().Where(name => name.StartsWith("pages/", StringComparison.Ordinal)))
        {
            using var reader = new StreamReader(assembly.GetManifestResourceStream(page)!);
            var words = reader.ReadToEnd();
            foreach (Match icon in Regex.Matches(words, @"SymbolIcon (?:Symbol=)?([A-Z]\w*\d)\b|\bSymbol=""([A-Z]\w*)""|Property=""Symbol"" Value=""([A-Z]\w*)"""))
            {
                yield return icon.Groups.Cast<Group>().Skip(1).Single(one => one.Success).Value;
            }
        }
    }

    [Theory]
    [InlineData("Regular")]
    [InlineData("Filled")]
    public void x_fr20_every_icon_a_page_names_is_drawn(string style)
    {
        var characters = Regex.Matches(File.ReadAllText(Path.Combine(Icons, $"Symbol{style}.cs")), @"(\w+) = 0x([0-9A-Fa-f]+)")
            .Cast<Match>()
            .ToDictionary(one => one.Groups[1].Value, one => int.Parse(one.Groups[2].Value, NumberStyles.HexNumber));
        var font = new GlyphTypeface(new Uri(Path.Combine(Icons, $"FluentSystemIcons-{style}.ttf")));

        var named = Named().Distinct().ToList();
        Assert.Contains("Home24", named);
        Assert.Contains("ChevronRight24", named);
        Assert.Contains("ErrorCircle24", named);
        var lost = named.Where(name =>
            !characters.TryGetValue(name, out var character)
            || character > char.MaxValue
            || !font.CharacterToGlyphMap.ContainsKey(character));
        Assert.Empty(lost);
    }
}
