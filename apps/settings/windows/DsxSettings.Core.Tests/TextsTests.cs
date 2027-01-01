using System.IO;
using System.Text.RegularExpressions;
using Xunit;

namespace Dsx.Settings.Core.Tests;

public class TextsTests
{
    public static IEnumerable<object[]> Languages => UiLanguage.All.Select(one => new object[] { one.Tag });

    private static string Page(string name)
    {
        using var stream = typeof(TextsTests).Assembly.GetManifestResourceStream($"pages/{name}.xaml")!;
        return new StreamReader(stream).ReadToEnd();
    }

    [Theory]
    [MemberData(nameof(Languages))]
    public void x_fr20_every_language_has_every_text_with_its_places(string tag)
    {
        static string Places(string text) =>
            string.Join(",", Regex.Matches(text, @"\{\d\}").Cast<Match>().Select(match => match.Value).OrderBy(one => one));

        var english = Texts.Table(UiLanguage.English);
        var table = Texts.Table(UiLanguage.FromTag(tag)!);
        Assert.Equal(english.Keys.OrderBy(key => key), table.Keys.OrderBy(key => key));
        Assert.All(table, text =>
        {
            Assert.False(string.IsNullOrWhiteSpace(text.Value));
            Assert.Equal(Places(english[text.Key]), Places(text.Value));
        });
    }

    [Fact]
    public void x_fr20_every_text_a_page_names_is_there()
    {
        var english = Texts.Table(UiLanguage.English);
        var pages = typeof(TextsTests).Assembly.GetManifestResourceNames()
            .Where(name => name.StartsWith("pages/", StringComparison.Ordinal)).ToList();
        Assert.Contains("pages/GeneralPage.xaml", pages);
        Assert.Contains("pages/GuideWindow.xaml", pages);
        foreach (var page in pages)
        {
            var words = Page(page.Substring("pages/".Length, page.Length - "pages/.xaml".Length));
            var named = Regex.Matches(words, @"\{l:Text ([\w-]+)\}").Cast<Match>().Select(match => match.Groups[1].Value);
            Assert.All(named, key => Assert.Contains(key, english.Keys));
        }
    }

    /// <summary>What the parts that every settings app shares ask of their app.</summary>
    [Theory]
    [InlineData("Close")]
    [InlineData("Cancel")]
    [InlineData("Minimize")]
    [InlineData("Maximize")]
    [InlineData("Restore")]
    [InlineData("Toggle_On")]
    [InlineData("Toggle_Off")]
    [InlineData("Pane_Toggle")]
    [InlineData("Item_Name")]
    [InlineData("Notice")]
    public void x_fr20_the_shared_window_has_its_words(string key) => Assert.Contains(key, Texts.Table(UiLanguage.English).Keys);

    [Fact]
    public void x_fr22_the_app_shows_winfsps_notice_with_its_link()
    {
        var page = Page("Notices");
        Assert.Contains("Text=\"WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos\"", page);
        Assert.Contains("NavigateUri=\"https://github.com/winfsp/winfsp\"", page);
    }
}
