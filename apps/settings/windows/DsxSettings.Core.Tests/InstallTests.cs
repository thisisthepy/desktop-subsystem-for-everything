using Xunit;

namespace Dsx.Settings.Core.Tests;

/// <summary>What is installed, started, moved and removed from the app.</summary>
public class InstallTests
{
    private static object First(string id, string user = "", bool guided = false, string state = "stopped") => new
    {
        id,
        name = id.ToUpperInvariant(),
        sandbox = false,
        @default = false,
        state,
        problem = "",
        options = new object[]
        {
            new { name = "default-user", @switch = false, value = user },
            new { name = "boot-command", @switch = false, value = "" },
            new { name = "host-name", @switch = false, value = id },
            new { name = "windows-programs", @switch = true, value = "on" },
        },
        shares = new[] { new { name = "drives", on = true }, new { name = "Documents", on = true } },
        folders = Array.Empty<string>(),
        ports = Array.Empty<object>(),
        desktops = new[]
        {
            new { id = "gnome", name = "GNOME", recommended = false, added = false, keeps_programs = true, state = "", problem = "" },
        },
        location = @"C:\distros\" + id,
        limit = 50L << 30,
        guided,
    };

    private static object Offered(string id, bool isDefault, bool inPieces = true) => new
    {
        id, name = id.ToUpperInvariant(), @default = isDefault, download = 200L << 20, in_pieces = inPieces, first = First(id),
    };

    private static readonly object[] None = Array.Empty<object>();

    private static (SettingsModel, FakeSubsystem, FakeKernels) Opened()
    {
        var program = new FakeSubsystem();
        var kernels = new FakeKernels();
        var model = new SettingsModel(new Texts(UiLanguage.English), new[] { (Kind.All[0], (ISubsystem)program) }, kernels);
        model.Follow();
        return (model, program, kernels);
    }

    private static GuideStep Step(SetupGuide guide, string title) => guide.Steps.Single(step => step.Title == title);

    /// <summary>Goes to the last step, and gives what it does there.</summary>
    private static Task Finish(SetupGuide guide)
    {
        while (!guide.IsLast)
        {
            Assert.True(guide.NextAsync().IsCompleted);
            Assert.False(guide.HasProblem, guide.Problem);
        }
        return guide.NextAsync();
    }

    [Fact]
    public async Task x_fr20_an_install_shows_how_far_it_is_and_its_system_takes_its_place()
    {
        var (model, program, _) = Opened();
        program.Offer(true, None, Offered("ubuntu", true));
        Assert.True(model.IsEmpty && model.CanInstall);
        var done = Finish(FilledIn(model.NewSystem(@"D:\linux")!));

        Assert.Equal(new[] { @"install --json --location D:\linux\ubuntu ubuntu" }, program.Asked);
        var coming = Assert.Single(model.Coming);
        Assert.False(model.IsEmpty || model.CanInstall);
        Assert.Null(model.NewSystem());
        Assert.Equal(("Preparing the download", true), (coming.Detail, coming.IsUnmeasured));
        program.Work(42);
        Assert.Equal(("Downloading, 42% done", false), (coming.Detail, coming.IsUnmeasured));
        program.Work(100);
        Assert.Equal("Making its files", coming.Detail);

        program.Offer(true, new[] { First("ubuntu") });
        Assert.Empty(model.Coming);
        Assert.Single(model.Instances);
        program.Worked(null);
        await done;
        Assert.Null(model.Error);
    }

    [Fact]
    public async Task x_fr20_an_install_is_cancelled_or_fails_with_its_reason_and_is_tried_again()
    {
        var (model, program, _) = Opened();
        program.Offer(true, None, Offered("ubuntu", true));
        var guide = FilledIn(model.NewSystem()!);
        var done = Finish(guide);
        var coming = model.Coming[0];
        program.Worked("no room");
        await done;
        Assert.Equal("It was not installed: no room", coming.Detail);
        Assert.Equal("Failed: no room", guide.Tasks[0].StateText);
        // Nothing was asked of a system that is not there.
        Assert.All(guide.Tasks.Skip(1), task => Assert.Equal("Waiting", task.StateText));
        Assert.True(guide.HasFailed && guide.NextText == "Try again");

        var again = coming.AgainAsync();
        Assert.True(coming.IsInstalling && !coming.HasFailed);
        coming.Cancel();
        await again;
        Assert.Empty(model.Coming);
        Assert.True(model.CanInstall && model.IsEmpty);
        Assert.Equal(new[] { "install --json ubuntu", "install --json ubuntu" }, program.Asked);
    }

    private static SetupGuide FilledIn(SetupGuide guide, string password = "secret word")
    {
        var fields = Step(guide, "User").Fields;
        fields[1].Value = password;
        fields[2].Value = password;
        return guide;
    }

    [Fact]
    public async Task x_fr20_dsls_guide_does_what_was_chosen_in_the_order_it_needs()
    {
        var (model, program, _) = Opened();
        program.Offer(true, None, Offered("ubuntu", true), Offered("other", false, false));
        var guide = model.NewSystem()!;
        Assert.Equal(new[] { "Operating system", "User", "Desktops", "Use it with this computer", "Getting features", "Check" },
            guide.Steps.Select(step => step.Title));
        // Everything of this computer is chosen, as the distribution begins with it.
        var shared = Step(guide, "Use it with this computer");
        Assert.Equal(new[] { "All drives", "Documents", "Run Windows programs" }, shared.Chosen.Select(choice => choice.Title));
        // One that is installed whole has nothing left to get.
        var system = guide.Steps[0];
        system.Choose(system.Choices[1], true);
        Assert.DoesNotContain(guide.Steps, step => step.Title == "Getting features");
        system.Choose(system.Choices[0], true);

        FilledIn(guide);
        shared = Step(guide, "Use it with this computer");
        shared.Choose(shared.Choices[0], false);
        var desktops = Step(guide, "Desktops");
        desktops.Choose(desktops.Choices[1], true);
        Assert.Equal("GNOME", Assert.Single(desktops.Chosen).Title);
        var features = Step(guide, "Getting features");
        features.Choose(features.Choices[1], true);
        var done = Finish(guide);
        program.Worked(null);
        await done;

        Assert.True(guide.IsDone);
        Assert.Equal(new[]
        {
            "install --json ubuntu", "share ubuntu drives off", "set-up-user ubuntu ana", "desktop ubuntu add gnome",
            "option ubuntu offline on", "guided ubuntu", "open-terminal ubuntu",
        }, program.Asked);
        // The password is in none of the words.
        Assert.Equal(new[] { "secret word" }, program.Lines);
    }

    [Theory]
    [InlineData("Ana", "a", "a", "A username starts with")]
    [InlineData("ana", "", "", "Type a password.")]
    [InlineData("ana", "a", "b", "The two passwords are not the same.")]
    public async Task l_fr11_the_guide_asks_for_a_user_that_the_distribution_takes(string name, string password, string again, string says)
    {
        var (model, program, _) = Opened();
        program.Offer(true, None, Offered("ubuntu", true));
        var guide = model.NewSystem()!;
        await guide.NextAsync();
        var fields = guide.Current.Fields;
        Assert.Equal("ana", fields[0].Value);
        (fields[0].Value, fields[1].Value, fields[2].Value) = (name, password, again);
        await guide.NextAsync();
        Assert.StartsWith(says, guide.Problem);
        Assert.Equal("User", guide.Current.Title);
        Assert.Empty(program.Asked);
    }

    [Fact]
    public void x_fr21_a_sandbox_says_so_first_and_begins_with_nothing_of_the_computer()
    {
        var (model, program, _) = Opened();
        var closed = new
        {
            id = "a", name = "A", sandbox = true, @default = true, state = "stopped", problem = "", guided = false,
            options = new[] { new { name = "default-user", @switch = false, value = "bo" } },
            shares = new[] { new { name = "drives", on = false }, new { name = "Documents", on = false } },
            folders = Array.Empty<string>(), ports = Array.Empty<object>(),
        };
        program.Offer(true, new object[] { closed, First("b") });
        var guide = model.FirstGuide(model.Instances[0])!;
        Assert.StartsWith("This is the same operating system as this computer's", guide.Current.Note);
        Assert.Empty(Step(guide, "Use it with this computer").Chosen);
        Assert.False(model.FirstGuide(model.Instances[1])!.Current.HasNote);
    }

    [Theory]
    [InlineData("ko", "\ubca0\ud0c0")]
    [InlineData("de", "A beta.")]
    public async Task x_fr39_what_dsl_says_of_a_desktop_is_shown_before_it_is_added(string language, string says)
    {
        var program = new FakeSubsystem();
        var model = new SettingsModel(new Texts(UiLanguage.FromTag(language)!), new[] { (Kind.All[0], (ISubsystem)program) },
            new FakeKernels());
        model.Follow();
        program.Offer(true, new object[]
        {
            new
            {
                id = "a", name = "A", sandbox = false, @default = true, state = "stopped", problem = "", guided = false,
                options = None, shares = None, folders = Array.Empty<string>(), ports = None,
                desktops = new[]
                {
                    new
                    {
                        id = "wildos-0.1", name = "Wild OS 0.1 Beta", recommended = false, added = false,
                        keeps_programs = false, state = "", problem = "",
                        notice = new { en = "A beta.", ko = "\ubca0\ud0c0" },
                    },
                },
            },
        });
        var instance = model.Instances[0];
        Assert.EndsWith("\n" + says, instance.Desktops[0].Detail);
        var step = model.FirstGuide(instance)!.Steps[0];
        Assert.EndsWith("\n" + says, step.Choices[1].Text);
        await instance.Desktops[0].AddAsync();
        Assert.Equal(new[] { "desktop a add wildos-0.1" }, program.Asked);
    }

    [Fact]
    public void l_fr11_a_user_who_is_there_is_not_asked_for_again()
    {
        var (model, program, _) = Opened();
        program.Offer(true, new[] { First("ubuntu"), First("zorin", "bo", true) });
        Assert.Equal("User", model.FirstGuide(model.Instances[0])!.Steps[0].Title);
        // Whoever was here before the guide was is not stopped by it, and can open it.
        Assert.Null(model.FirstGuide(model.Instances[1]));
        Assert.DoesNotContain(model.GuideAgain(model.Instances[1]).Steps, step => step.Title == "User");
    }

    [Fact]
    public async Task x_fr20_dsxs_guide_opens_once_for_who_has_no_system()
    {
        var (model, program, kernels) = Opened();
        Assert.Null(model.FirstGuide());
        program.Offer(false, None, Offered("ubuntu", true));
        var guide = model.FirstGuide()!;
        Assert.Null(model.FirstGuide());
        guide.Leave();
        guide.Leave();
        Assert.Equal(new[] { "guided" }, program.Asked);

        // DSL, DSW where it has an installer, and nothing else to press.
        guide = model.GuideAgain();
        var choose = Step(guide, "Choose systems");
        Assert.Equal(new[] { "DSL", "DSW" }, choose.Choices.Select(choice => choice.Title));
        choose.Choose(choose.Choices[1], true);
        await Finish(guide);
        Assert.Equal(new[] { "page" }, kernels.Asked);
        // Which Linux it is, is asked next, and nothing was downloaded until then.
        Assert.Equal("Operating system", guide.Following!()!.Current.Title);

        guide = model.GuideAgain();
        choose = Step(guide, "Choose systems");
        choose.Choose(choose.Choices[0], false);
        Assert.DoesNotContain(guide.Steps, step => step.Title == "Location");
        while (guide.Current != choose)
        {
            await guide.NextAsync();
        }
        await guide.NextAsync();
        Assert.Equal("Choose at least one.", guide.Problem);
    }

    [Fact]
    public void x_fr20_no_guide_opens_for_who_updated()
    {
        var (model, program, _) = Opened();
        program.Offer(true, None, Offered("ubuntu", true));
        Assert.Null(model.FirstGuide());
        program.Offer(false, new[] { First("zorin", "bo", true) }, Offered("ubuntu", true));
        Assert.Null(model.FirstGuide());
        // A program that says nothing of it is of before.
        program.Say(false, First("zorin", "bo", true));
        Assert.Null(model.FirstGuide());
    }

    [Fact]
    public void x_fr20_a_kind_that_is_its_kernel_alone_says_so_and_has_no_dead_button()
    {
        var (model, _, kernels) = Opened();
        var (dsw, dsg) = (model.Kernels[0], model.Kernels[1]);
        Assert.Equal(("DSW", "Install", true), (dsw.Title, dsw.Button, dsw.CanPress));
        Assert.Contains("only gets as far as starting its kernel", dsw.About);
        Assert.Equal(("There is no installer for this computer.", false), (dsg.Detail, dsg.CanPress));
        dsw.Press();
        kernels.Installed = "dsw";
        // The user comes back from the installer.
        model.Follow();
        Assert.Equal("Start the kernel", dsw.Button);
        dsw.Press();
        Assert.Equal(new[] { "page", "start dsw" }, kernels.Asked);
        Assert.Equal("no terminal", model.Error);
    }

    [Fact]
    public async Task l_fr13_a_system_is_started_restarted_stopped_and_removed_alone()
    {
        var (model, program, _) = Opened();
        program.Offer(true, new[] { First("a"), First("b", state: "running") });
        var (off, on) = (model.Instances[0], model.Instances[1]);
        Assert.Equal(("Start", true, false), (off.StartText, off.CanStart, off.CanStop));
        Assert.Equal(("Restart", true, true), (on.StartText, on.CanStart, on.CanStop));
        await off.StartAsync();
        await on.StartAsync();
        await on.StopAsync();
        await off.RemoveAsync();
        Assert.Equal(new[] { "start a", "stop b", "start b", "stop b", "remove a" }, program.Asked);
        // One that did not end is not started a second time.
        program.Refuses = "busy";
        await on.StartAsync();
        Assert.Equal("stop b", program.Asked.Last());
        Assert.Equal("busy", model.Error);
    }

    [Fact]
    public async Task l_fr14_l_fr15_a_systems_files_are_moved_limited_and_backed_up()
    {
        var (model, program, _) = Opened();
        program.Offer(true, new[] { First("a") });
        var a = model.Instances[0];
        Assert.Equal((@"C:\distros\a", "50GB"), (a.Location, a.Limit));
        Assert.Contains(@"D:\linux\a", a.MoveQuestion(@"D:\linux"));
        await a.MoveAsync(@"D:\linux");
        await a.SetLimitAsync(" 50GB ");
        await a.SetLimitAsync("80GB");
        await a.SetLimitAsync("");
        await a.BackUpAsync(@"D:\a.tar.gz");
        await a.BackUpAsync(@"D:\a.tar.xz");
        await a.BackUpAsync(@"D:\a.tar");
        Assert.Equal(new[]
        {
            @"move a D:\linux\a", "limit a 80GB", "limit a none",
            @"export a D:\a.tar.gz --gzip --stop", @"export a D:\a.tar.xz --xz --stop", @"export a D:\a.tar --stop",
        }, program.Asked);
    }

    [Fact]
    public void x_nfr2_what_it_takes_is_asked_while_a_page_shows_it_and_no_more()
    {
        var (model, program, _) = Opened();
        program.Offer(true, new[] { First("a", state: "running") });
        var a = model.Instances[0];
        Assert.Empty(program.Asked);
        program.Answers = """
            {"distributions":[{"disk_bytes":3221225472,"memory":{"private_kb":204800,"shared_kb":102400,"anonymous_kb":256000,"file_kb":51200},
            "desktops":[{"name":"Zorin","disk_bytes":1073741824,"memory":null}]}]}
            """;
        a.Usage.Seen(true);
        Assert.Equal(("3 GB", "300 MB", "200 MB", "100 MB"),
            (a.Usage.Disk, a.Usage.Memory, a.Usage.PrivateMemory, a.Usage.SharedMemory));
        Assert.Equal(new Usage.Part("Zorin", "1 GB", "Stopped"), Assert.Single(a.Usage.Desktops));
        // Another report of the same changes nothing, and its end is asked about.
        program.Offer(true, new[] { First("a", state: "running") });
        program.Answers = """{"distributions":[{"disk_bytes":1024,"memory":null,"desktops":[]}]}""";
        program.Offer(true, new[] { First("a") });
        Assert.True(a.Usage.HasNoMemory && !a.Usage.HasDesktops);
        a.Usage.Seen(false);
        program.Offer(true, new[] { First("a", state: "running") });
        Assert.Equal(new[] { "status a --json", "status a --json" }, program.Asked);
    }

    [Fact]
    public void x_fr20_every_setting_is_on_one_page()
    {
        var (model, program, _) = Opened();
        program.Offer(true, new[] { First("a") });
        var a = model.Instances[0];
        Assert.Equal(new[] { "boot-command", "windows-programs" }, a.GeneralOptions.Select(one => one.Value.Name));
        Assert.Equal(new[] { "default-user" }, a.UserOptions.Select(one => one.Value.Name));
        Assert.Equal(new[] { "host-name" }, a.NetworkOptions.Select(one => one.Value.Name));
        var row = a.UserOptions[0];
        program.Offer(true, new[] { First("a", "bo") });
        Assert.Same(row, a.UserOptions[0]);
        model.Show(a);
        Assert.Equal("A - DSX Settings", model.WindowTitle);
    }
}
