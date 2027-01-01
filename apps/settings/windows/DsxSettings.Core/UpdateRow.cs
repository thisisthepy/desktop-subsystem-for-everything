using System.Globalization;
using System.Text.Json;

namespace Dsx.Settings.Core;

/// <summary>A subsystem's version, and how the app has it updated. The app never looks for an
/// update by itself.</summary>
public sealed class UpdateRow : Shown
{
    private enum Step { Unasked, Checking, Newest, Newer, Updating, Failed }

    private readonly Kind _kind;
    private readonly ISubsystem _program;
    private readonly ITextSource _text;
    private Step _step;
    private string _version = "";
    private string _newer = "";
    private string _failure = "";
    // Distributions run, which an update shuts down.
    private bool _runs;
    // The program said that an update shuts something down, which may be another user's.
    private bool _stops;

    public UpdateRow(Kind kind, ISubsystem program, ITextSource text)
    {
        _kind = kind;
        _program = program;
        _text = text;
    }

    /// <summary>The version is known.</summary>
    public bool IsKnown => _version.Length > 0;

    public string Version => _version;

    /// <summary>"DSL 0.1.0".</summary>
    public string Title => _kind.Tag.ToUpperInvariant() + " " + _version;

    public string Description => _step switch
    {
        Step.Checking => _text.Get("Update_Checking"),
        Step.Newest => _text.Get("Update_None"),
        Step.Newer when ShutsDown => Newer + "\n" + _text.Get("Update_Stops"),
        Step.Newer => Newer,
        Step.Updating => _text.Get("Update_Doing"),
        Step.Failed => _failure,
        _ => "",
    };

    public bool HasDescription => Description.Length > 0;

    /// <summary>What the button does. It says so when it shuts distributions down.</summary>
    public string Button => _text.Get(_step is Step.Newer or Step.Updating
        ? ShutsDown ? "Update_StopDo" : "Update_Do"
        : "Update_Check");

    public string ButtonName => AccessibleText.ItemName(_text, Button, Title);
    public bool CanPress => _step is not (Step.Checking or Step.Updating);

    private bool ShutsDown => _runs || _stops;

    private string Newer => string.Format(CultureInfo.CurrentCulture, _text.Get("Update_New"), _newer);

    internal void Tell(Report report)
    {
        // What was known of another version says nothing of this one.
        if (_version != report.Version)
        {
            _version = report.Version;
            _step = Step.Unasked;
        }
        _runs = report.Unreachable || report.Instances.Any(one => one.State != "stopped");
        Changed();
    }

    /// <summary>Does what the button says.</summary>
    public async Task PressAsync()
    {
        if (!CanPress)
        {
            return;
        }
        if (_step == Step.Newer)
        {
            // Should a distribution have started meanwhile, the program refuses.
            var words = ShutsDown ? new[] { "update", "--stop" } : new[] { "update" };
            To(Step.Updating);
            var why = await _program.DoAsync(words);
            if (why is not null)
            {
                Fail("Update_Failed", why);
            }
            else if (_step == Step.Updating)
            {
                // The version that is told next says that it is installed.
                To(Step.Unasked);
            }
            return;
        }
        To(Step.Checking);
        var (printed, failure) = await _program.AskAsync("update", "--check", "--json");
        if (failure is not null)
        {
            Fail("Update_Unchecked", failure);
            return;
        }
        try
        {
            using var answer = JsonDocument.Parse(printed);
            var newer = answer.RootElement.GetProperty("newer").GetString();
            _newer = newer ?? "";
            _stops = answer.RootElement.TryGetProperty("stops", out var stops) && stops.GetBoolean();
            To(newer is null ? Step.Newest : Step.Newer);
        }
        catch (Exception e) when (e is JsonException or KeyNotFoundException or InvalidOperationException)
        {
            Fail("Update_Unchecked", e.Message);
        }
    }

    private void Fail(string what, string why)
    {
        _failure = string.Format(CultureInfo.CurrentCulture, _text.Get("Notice"), _text.Get(what), why);
        To(Step.Failed);
    }

    private void To(Step step)
    {
        _step = step;
        Changed();
    }
}
