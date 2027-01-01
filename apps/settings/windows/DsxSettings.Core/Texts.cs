using System.Text.Json;

namespace Dsx.Settings.Core;

/// <summary>The texts of one language, from its table in <c>apps/settings/texts</c>. A key that
/// table lacks is read in English, and one that English lacks is given back.</summary>
public sealed class Texts : ITextSource
{
    private readonly Dictionary<string, string> _texts;

    public Texts(UiLanguage language)
    {
        Language = language.Tag;
        _texts = Table(UiLanguage.English);
        foreach (var text in Table(language))
        {
            _texts[text.Key] = text.Value;
        }
    }

    public string Language { get; }

    public string Get(string key) => _texts.TryGetValue(key, out var text) ? text : key;

    /// <summary>What the table of <paramref name="language"/> itself has.</summary>
    public static Dictionary<string, string> Table(UiLanguage language)
    {
        using var stream = typeof(Texts).Assembly.GetManifestResourceStream($"texts/{language.Tag}.json")
            ?? throw new InvalidOperationException($"the app was built without its texts in {language.Tag}");
        return JsonSerializer.Deserialize<Dictionary<string, string>>(stream) ?? new Dictionary<string, string>();
    }
}
