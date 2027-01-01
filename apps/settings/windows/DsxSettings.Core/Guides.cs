using System.Globalization;
using System.Text.RegularExpressions;

namespace Dsx.Settings.Core;

/// <summary>The first settings: those of DSX, for who has no system yet, and those of a system of DSL. Each
/// step asks for something that can be set in the settings as well, and nothing is there that cannot be
/// done.</summary>
public sealed class Guides
{
    private static readonly Regex UserName = new("^[a-z_][a-z0-9_-]{0,31}$", RegexOptions.CultureInvariant);

    private readonly ITextSource _text;

    public Guides(ITextSource text) => _text = text;

    private string Get(string key) => _text.Get(key);

    private string Format(string key, object value) => string.Format(CultureInfo.CurrentCulture, _text.Get(key), value);

    /// <summary>What DSX is and which systems to have. DSL's own guide follows when it was chosen, since which
    /// Linux it is and so what is downloaded is only known there: nothing is kept of a choice that was not
    /// made to its end.</summary>
    internal SetupGuide OfDsx(IReadOnlyList<KernelRow> kernels, Func<string?, SetupGuide?> system, Action left)
    {
        var dsl = new GuideChoice("DSL", Get("About_dsl")) { IsRecommended = true, IsChosen = true };
        var others = kernels.Where(kernel => kernel.IsOffered && !kernel.IsInstalled)
            .Select(kernel => (Kernel: kernel, Choice: new GuideChoice(kernel.Title, kernel.About))).ToList();
        var usual = new GuideChoice(Get("Place_Default"), Get("Place_DefaultText")) { IsRecommended = true, IsChosen = true };
        var other = new GuideChoice(Get("Place_Other"), Get("Place_OtherText")) { TakesFolder = true };
        var choose = new GuideStep(Get("Choose_Title"), Get("Choose_Text"))
        {
            Choices = new[] { dsl }.Concat(others.Select(one => one.Choice)).ToList(),
            Check = () => dsl.IsChosen || others.Any(one => one.Choice.IsChosen) ? null : Get("Choose_Nothing"),
        };
        var steps = new[]
        {
            new GuideStep(Get("Dsx_Title"), Get("Dsx_Text"))
            {
                Picture = new[] { new GuideBoxes("DSL\n" + Get("Dsx_dsl"), "DSW\n" + Get("Dsx_dsw"), "DSG\n" + Get("Dsx_dsg")) },
            },
            new GuideStep(Get("Systems_Title"), Get("Systems_Text"))
            {
                Picture = new[]
                {
                    new GuideBoxes("GNOME", "KDE Plasma", "Android\n" + Get("Systems_Android")),
                    new GuideBoxes(Get("Systems_Shared")),
                    new GuideBoxes(Get("Systems_Own")),
                },
            },
            choose,
            new GuideStep(Get("Place_Title"), Get("Place_Text"))
            {
                IsNeeded = () => dsl.IsChosen,
                IsSingle = true,
                Choices = new[] { usual, other },
                Check = () => other.IsChosen && !other.HasFolder ? Get("Place_Nothing") : null,
            },
            new GuideStep(Get("Guide_Check"), Get("Check_Dsx")),
        };
        return new SetupGuide(_text, Format("Guide_Title", "DSX"), steps, Get("Guide_Go"),
            () => others.Where(one => one.Choice.IsChosen)
                .Select(one => new GuideTask(_text, Format("Task_Page", one.Kernel.Title), _ => Task.FromResult(one.Kernel.Do())))
                .ToList(),
            left)
        {
            Following = () => dsl.IsChosen ? system(other.IsChosen ? other.Folder : null) : null,
        };
    }

    /// <summary>A new system of DSL, in a folder of its own in <paramref name="folder"/> or where systems are
    /// kept. Which one it is, is the first thing that is asked.</summary>
    internal SetupGuide OfNew(IReadOnlyList<InstallRow> offers, string suggested, string? folder)
    {
        var systems = offers.Select(offer => (Offer: offer, Choice: new GuideChoice(offer.Title, offer.DownloadText)
        {
            IsRecommended = offer.Value.Default,
            IsChosen = offer.Value.Default,
        })).ToList();
        if (!systems.Any(one => one.Choice.IsChosen))
        {
            systems[0].Choice.IsChosen = true;
        }
        InstallRow Offer() => systems.First(one => one.Choice.IsChosen).Offer;
        var system = new GuideStep(Get("Os_Title"), Get("Os_Text"))
        {
            IsSingle = true,
            Choices = systems.Select(one => one.Choice).ToList(),
            Note = NoteOf(offers[0].Value.First),
        };
        // Each system has questions of its own.
        var asked = systems.ToDictionary(one => one.Offer, one => new Questions(this, one.Offer.Value.First,
            one.Offer.Value.InPieces, suggested, () => Offer() == one.Offer));
        var steps = new[] { system }.Concat(asked.Values.SelectMany(one => one.Steps)).Append(Last()).ToList();
        return new SetupGuide(_text, Format("Guide_Title", "DSL"), steps, Get("Start"), () =>
        {
            var offer = Offer();
            var install = new GuideTask(_text, Format("Task_Install", offer.Title), async task =>
            {
                void Tell(object? sender, System.ComponentModel.PropertyChangedEventArgs e) => task.Say(offer.Detail);
                offer.PropertyChanged += Tell;
                try
                {
                    return await offer.InstallAsync(folder);
                }
                finally
                {
                    offer.PropertyChanged -= Tell;
                }
            });
            return new[] { install }.Concat(asked[offer].Tasks(offer.Program, install, true)).ToList();
        }, () => { });
    }

    /// <summary>A system of DSL that is installed. A user who is there already is not asked for
    /// again.</summary>
    internal SetupGuide OfInstance(InstanceRow instance, string suggested)
    {
        var asked = new Questions(this, instance.Value, instance.Value.Features is not null, suggested, () => true);
        var steps = asked.Steps.Append(Last()).ToList();
        steps.First(step => step.IsNeeded()).Note = NoteOf(instance.Value);
        return new SetupGuide(_text, Format("Guide_Title", instance.Name), steps, Get("Start"),
            () => asked.Tasks(instance.Program, null, false),
            () => _ = instance.Program.DoAsync("guided", instance.Value.Id));
    }

    /// <summary>That a system is a sandbox. Its own program says so, as it says what a sandbox begins with: which
    /// systems are, and what of the computer they see at first, is written there alone.</summary>
    private string NoteOf(Instance system) => system.Sandbox ? Get("Sandbox_Text") : "";

    private GuideStep Last() => new(Get("Guide_Check"), Get("Check_Dsl"));

    /// <summary>What is asked about one system.</summary>
    private sealed class Questions
    {
        private readonly Guides _guides;
        private readonly Instance _first;
        private readonly GuideField _name;
        private readonly GuideField _password;
        private readonly GuideField _again;
        private readonly List<(Desktop? Desktop, GuideChoice Choice)> _desktops;
        private readonly List<(string[] Words, bool WasOn, GuideChoice Choice)> _shared;
        private readonly GuideChoice _all;
        private readonly bool _needsUser;

        public Questions(Guides guides, Instance first, bool inPieces, string suggested, Func<bool> isAsked)
        {
            _guides = guides;
            _first = first;
            string Get(string key) => guides.Get(key);
            _needsUser = first.Options.Any(option => option.Name == "default-user" && option.Value.Length == 0);
            _name = new GuideField(Get("User_Name"), false, suggested);
            _password = new GuideField(Get("User_Password"), true);
            _again = new GuideField(Get("User_PasswordAgain"), true);

            _desktops = new List<(Desktop?, GuideChoice)>
            {
                (null, new GuideChoice(Get("Desk_None"), Get("Desk_NoneText")) { IsRecommended = true, IsChosen = true }),
            };
            _desktops.AddRange((first.Desktops ?? Array.Empty<Desktop>()).Where(desktop => !desktop.Added)
                .Select(desktop => ((Desktop?)desktop,
                    new GuideChoice(desktop.Name, string.Join("\n", new[]
                    {
                        Get(desktop.KeepsPrograms ? "Desktop_Same" : "Desktop_Apart"), desktop.NoticeIn(guides._text.Language),
                    }.Where(line => line is not null))))));

            // As the system's program says it begins: all of it, and of a sandbox nothing.
            var programs = first.Options.FirstOrDefault(option => option.Name == "windows-programs");
            _shared = first.Shares.Select(share => (new[] { "share", share.Name }, share.On,
                new GuideChoice(Get("Share_" + share.Name), share.Name == "drives" && programs is not null ? Get("Pc_Drives") : "")
                {
                    IsChosen = share.On,
                })).ToList();
            if (programs is not null)
            {
                _shared.Add((new[] { "option", programs.Name }, programs.Value == "on",
                    new GuideChoice(Get("Option_windows-programs"), Get("Pc_Programs")) { IsChosen = programs.Value == "on" }));
            }

            var whenUsed = new GuideChoice(Get("Bring_Use"), Get("Bring_UseText"))
            {
                IsRecommended = true,
                IsChosen = first.Features?.Offline.On != true,
            };
            _all = new GuideChoice(Get("Bring_All"), Get("Bring_AllText")) { IsChosen = !whenUsed.IsChosen };

            Steps = new[]
            {
                new GuideStep(Get("Page_User"), Get("User_GuideText"))
                {
                    IsNeeded = () => isAsked() && _needsUser,
                    Fields = new[] { _name, _password, _again },
                    Check = CheckUser,
                },
                new GuideStep(Get("Desktops_Title"), Get("Desk_Text"))
                {
                    IsNeeded = () => isAsked() && _desktops.Count > 1,
                    IsSingle = true,
                    Choices = _desktops.Select(one => one.Choice).ToList(),
                },
                new GuideStep(Get("Pc_Title"), Get(programs is null ? "Pc_FoldersText" : "Pc_Text"))
                {
                    IsNeeded = () => isAsked() && _shared.Count > 0,
                    Choices = _shared.Select(one => one.Choice).ToList(),
                },
                new GuideStep(Get("Bring_Title"), Get("Bring_Text"))
                {
                    IsNeeded = () => isAsked() && inPieces,
                    IsSingle = true,
                    Choices = new[] { whenUsed, _all },
                },
            };
        }

        public IReadOnlyList<GuideStep> Steps { get; }

        private string? CheckUser() =>
            !UserName.IsMatch(_name.Value.Trim()) ? _guides.Get("User_BadName")
            : _password.Value.Length == 0 ? _guides.Get("User_BadPassword")
            : _password.Value != _again.Value ? _guides.Get("User_Differs")
            : null;

        /// <summary>What was chosen, as what the system's program is to do. What a start reads is before the
        /// first one that starts it.</summary>
        public IReadOnlyList<GuideTask> Tasks(ISubsystem program, GuideTask? install, bool isNew)
        {
            var id = _first.Id;
            var all = new List<GuideTask>();
            void Add(string title, Func<Task<string?>> work) =>
                all.Add(new GuideTask(_guides._text, title, _ => work()) { Needs = install });

            var changed = _shared.Where(one => one.Choice.IsChosen != one.WasOn).ToList();
            if (changed.Count > 0)
            {
                Add(_guides.Get("Pc_Title"), async () =>
                {
                    foreach (var (words, _, choice) in changed)
                    {
                        var on = choice.IsChosen ? "on" : "off";
                        if (await program.DoAsync(words[0], id, words[1], on) is { } why)
                        {
                            return why;
                        }
                    }
                    return null;
                });
            }
            if (_needsUser)
            {
                var name = _name.Value.Trim();
                Add(_guides.Format("Task_User", name), () => program.DoWithAsync(_password.Value, "set-up-user", id, name));
            }
            if (_desktops.FirstOrDefault(one => one.Choice.IsChosen).Desktop is { } desktop)
            {
                Add(_guides.Format("Task_Desktop", desktop.Name), () => program.DoAsync("desktop", id, "add", desktop.Id));
            }
            if (_all.IsChosen != (_first.Features?.Offline.On == true))
            {
                Add(_guides.Get(_all.IsChosen ? "Bring_All" : "Bring_Use"),
                    () => program.DoAsync("option", id, "offline", _all.IsChosen ? "on" : "off"));
            }
            Add(_guides.Get("Task_Terminal"), async () =>
            {
                if (isNew)
                {
                    // It was gone through before the system was there. Should this fail, it is offered once more.
                    await program.DoAsync("guided", id);
                }
                return await program.DoAsync("open-terminal", id);
            });
            return all;
        }
    }
}
