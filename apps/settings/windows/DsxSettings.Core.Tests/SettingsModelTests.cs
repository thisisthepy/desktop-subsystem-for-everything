using System.Text.Json;
using Xunit;

namespace Dsx.Settings.Core.Tests;

public class SettingsModelTests
{
    private static object Instance(string id, string state = "running", bool sandbox = false, params object[] ports) =>
        Instance("ana", id, state, sandbox, ports);

    private static object Instance(string user, string id, string state, bool sandbox, object[] ports) => new
    {
        id,
        name = id.ToUpperInvariant(),
        sandbox,
        @default = id == "ubuntu",
        state,
        problem = "",
        options = new[]
        {
            new { name = "default-user", @switch = false, value = user, chosen = true },
            new { name = "boot-command", @switch = false, value = "date", chosen = true },
            new { name = "hosts-file", @switch = true, value = "on", chosen = false },
        },
        shares = new[] { new { name = "drives", on = false }, new { name = "Documents", on = true } },
        folders = new[] { @"D:\work" },
        disks = new[]
        {
            new { disk = @"\\.\PHYSICALDRIVE1", name = "sda", places = new[] { "/media/PHYSICALDRIVE1p1" } },
            new { disk = @"D:\a disk.vhdx", name = "sdb", places = Array.Empty<string>() },
        },
        ports,
    };

    private static object Port(int port, string program = "python3", bool open = true, int? host = null, bool taken = false, bool udp = false) => new
    {
        port,
        udp,
        program,
        listening = program.Length > 0,
        open,
        host_port = host ?? port,
        taken,
        changeable = true,
    };

    private static (SettingsModel, FakeSubsystem) Opened()
    {
        var program = new FakeSubsystem();
        var model = new SettingsModel(new Texts(UiLanguage.English), new[] { (Kind.All[0], (ISubsystem)program) }, new FakeKernels());
        model.Follow();
        return (model, program);
    }

    [Fact]
    public void x_fr20_two_distributions_are_two_entries_with_values_of_their_own()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("ubuntu", "running", false, Port(3000)), Instance("zorin", "stopped", true));

        Assert.Equal(new[] { "UBUNTU", "ZORIN" }, model.Instances.Select(one => one.Name));
        Assert.Equal(new[] { "Running", "Stopped" }, model.Instances.Select(one => one.StateText));
        Assert.Equal(new[] { false, true }, model.Instances.Select(one => one.IsSandbox));
        Assert.Contains("Sandbox", model.Instances[1].Spoken);
        Assert.Single(model.Instances[0].Ports);
        Assert.True(model.Instances[1].HasNoPorts);
    }

    [Fact]
    public void x_fr20_a_removed_distribution_leaves_the_list_and_its_page_and_no_other()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("ubuntu"), Instance("zorin"));
        var zorin = model.Instances[1];
        model.Show(model.Instances[0]);

        program.Say(false, Instance("zorin"));

        Assert.True(model.IsList);
        Assert.Same(zorin, Assert.Single(model.Instances));
        program.Say(false);
        Assert.True(model.IsEmpty);
    }

    private static object Feature(string name, string state, bool chosen, long size, string? last = null) => new
    {
        name,
        state,
        chosen,
        size,
        frees = size,
        comes = 4L << 20,
        last_used = last,
    };

    private static object InPieces(params object[] features) => InPieces(false, features);

    private static object InPieces(bool offline, object[] features) => new
    {
        id = "ubuntu",
        name = "UBUNTU",
        sandbox = false,
        @default = true,
        state = "running",
        problem = "",
        options = Array.Empty<object>(),
        shares = Array.Empty<object>(),
        folders = Array.Empty<string>(),
        ports = Array.Empty<object>(),
        features = new
        {
            always = 2L << 20,
            shared = 0,
            options = new[]
            {
                new { name = "unused-features", @switch = true, value = "on" },
                new { name = "days-once", @switch = false, value = "7" },
            },
            features,
            offline = new { on = offline, here = 3L << 20, whole = 8L << 20 },
        },
    };

    private static object WithDesktops(params object[] desktops) => new
    {
        id = "ubuntu",
        name = "UBUNTU",
        sandbox = false,
        @default = true,
        state = "running",
        problem = "",
        options = Array.Empty<object>(),
        shares = Array.Empty<object>(),
        folders = Array.Empty<string>(),
        ports = Array.Empty<object>(),
        desktops,
    };

    private static object Desktop(string id, bool keeps, bool added, string state, bool recommended = false) => new
    {
        id, name = id.ToUpperInvariant(), recommended, added, keeps_programs = keeps, state, problem = "",
    };

    [Fact]
    public async Task x_fr39_a_desktop_is_under_its_distribution_and_says_whose_programs_it_has()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("zorin"),
            WithDesktops(Desktop("zorin", false, false, "", true), Desktop("gnome", true, false, "")));
        Assert.Equal(2, model.Instances.Count);
        Assert.False(model.Instances[0].HasDesktops);
        var desktops = model.Instances[1].Desktops;
        Assert.StartsWith("Recommended\nIt has its own files.", desktops[0].Detail);
        Assert.Equal("The programs you installed in this distribution stay available.", desktops[1].Detail);
        await desktops[0].AddAsync();
        await desktops[1].AddAsync();

        program.Say(false, Instance("zorin"),
            WithDesktops(Desktop("zorin", false, true, "stopped", true), Desktop("gnome", true, true, "")));
        Assert.StartsWith("Stopped\n", desktops[0].Detail);
        Assert.StartsWith("Added\n", desktops[1].Detail);
        await desktops[1].RemoveAsync();
        // Its files go with the second press, after it was said.
        await desktops[0].RemoveAsync();
        Assert.Equal(("Its programs and its files on this computer will be deleted.", "Delete its files"),
            (desktops[0].Detail, desktops[0].RemoveText));
        Assert.Equal(3, program.Asked.Count);
        await desktops[0].RemoveAsync();
        Assert.Equal(new[]
        {
            "desktop ubuntu add zorin", "desktop ubuntu add gnome", "desktop ubuntu remove gnome",
            "desktop ubuntu remove zorin",
        }, program.Asked);
    }

    [Fact]
    public async Task x_fr38_features_are_shown_found_added_and_removed()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("zorin"), InPieces(Feature("bash", "always", false, 0),
            Feature("less", "as used", false, 1536 << 10, "2026-12-27"), Feature("python3", "none", true, 0)));
        // One that was installed whole has none.
        Assert.False(model.Instances[0].Features.IsShown);
        var features = model.Instances[1].Features;
        Assert.True(features.IsShown);
        Assert.Equal("2 MB", features.AlwaysSize);
        Assert.Equal(new[] { "Remove unused features", "Days after one day of use" }, features.Options.Select(one => one.Title));

        // What is on this computer, and every one that a search finds.
        var less = Assert.Single(features.Rows);
        Assert.Equal("less", less.Title);
        Assert.StartsWith("On this computer as far as it was used, Last used on ", less.Detail);
        Assert.True(less.OffersAdd && less.OffersRemove && features.CanRemoveUnchosen);
        features.Search = " S";
        Assert.Equal(new[] { "bash", "less" }, features.Rows.Select(one => one.Title));
        Assert.False(features.Rows[0].OffersAdd || features.Rows[0].OffersRemove);
        features.Search = "nothing";
        Assert.True(features.HasNoMatch);
        features.Search = "py";
        var python = Assert.Single(features.Rows);
        Assert.Equal("Not on this computer, Chosen by you", python.Detail);
        Assert.Equal("Adding it downloads 4 MB", python.AddTip);

        await python.AddAsync();
        await less.RemoveAsync();
        await features.RemoveUnchosenAsync();
        await features.Options[1].SetTextAsync("3");
        Assert.Equal(new[]
        {
            "features ubuntu add python3", "features ubuntu remove less",
            "features ubuntu remove --unchosen", "option ubuntu days-once 3",
        }, program.Asked);
    }

    [Fact]
    public async Task l_fr8_the_cuda_runtime_is_on_the_features_page_where_the_program_tells_of_it()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("ubuntu"));
        var ubuntu = model.Instances[0];
        Assert.False(ubuntu.HasGpu || ubuntu.HasFeaturesPage);

        program.Say(false, new
        {
            id = "ubuntu", name = "UBUNTU", sandbox = false, @default = true, state = "running", problem = "",
            options = new[] { new { name = "cuda-runtime", @switch = true, value = "on", chosen = false } },
            shares = Array.Empty<object>(), folders = Array.Empty<string>(), ports = Array.Empty<object>(),
        });
        // It is there for a system that was installed whole too.
        Assert.True(ubuntu.HasGpu && ubuntu.HasFeaturesPage && !ubuntu.Features.IsShown);
        Assert.Empty(ubuntu.GeneralOptions);
        var runtime = Assert.Single(ubuntu.GpuOptions);
        Assert.Equal(("Use the CUDA runtime of Windows", true), (runtime.Title, runtime.IsOn));
        await runtime.SetOnAsync(false);
        Assert.Equal(new[] { "option ubuntu cuda-runtime off" }, program.Asked);
    }

    [Fact]
    public async Task x_fr37_how_much_is_to_come_is_shown_before_all_is_used_offline()
    {
        var (model, program) = Opened();
        program.Say(false, InPieces(false, new[] { Feature("less", "as used", false, 1) }));
        var features = model.Instances[0].Features;
        Assert.StartsWith("Downloads another 5 MB.", features.OfflineText);
        Assert.True(!features.IsOffline && features.CanRemoveUnchosen);
        await features.SetOfflineAsync(true);
        program.Say(false, InPieces(true, new[] { Feature("less", "always", false, 1) }));
        Assert.StartsWith("3 MB of 8 MB are on this computer.", features.OfflineText);
        Assert.True(features.IsOffline && features.CanSetOffline);
        // Nothing goes before that ends.
        Assert.False(features.CanRemoveUnchosen || features.Rows[0].OffersRemove);
        await features.SetOfflineAsync(false);
        Assert.Equal(new[] { "option ubuntu offline on", "option ubuntu offline off" }, program.Asked);
    }

    [Fact]
    public void x_fr38_many_features_are_drawn_a_part_at_a_time()
    {
        var (model, program) = Opened();
        program.Say(false, InPieces(Enumerable.Range(0, 250).Select(i => Feature($"one{i:000}", "as used", false, 1)).ToArray()));
        var features = model.Instances[0].Features;
        Assert.Equal((100, true, "100 of 250 shown"), (features.Rows.Count, features.HasMore, features.Count));
        features.ShowMore();
        features.ShowMore();
        Assert.Equal((250, false), (features.Rows.Count, features.HasMore));
    }

    [Fact]
    public async Task l_fr16_a_disk_is_shown_where_it_is_and_taken_away_by_its_name()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("ubuntu"));
        var disks = model.Instances[0].AttachedDisks;

        Assert.True(model.Instances[0].HasAttachedDisks);
        Assert.Equal(new[] { "/media/PHYSICALDRIVE1p1", "/dev/sdb" }, disks.Select(one => one.Where));
        await disks[1].DetachAsync();

        Assert.Equal(new[] { @"unmount D:\a disk.vhdx" }, program.Asked);
    }

    [Fact]
    public async Task x_fr20_sharing_a_folder_is_asked_of_that_distribution_alone()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("ubuntu"), Instance("zorin"));
        var zorin = model.Instances[1];

        Assert.Equal(new[] { "All drives", "Documents" }, zorin.Shares.Select(one => one.Title));
        await zorin.Shares[1].SetAsync(false);
        await zorin.AddFolderAsync(@"D:\my files");
        await zorin.Folders[0].RemoveAsync();

        Assert.Equal(new[]
        {
            "share zorin Documents off", @"share zorin D:\my files on", @"share zorin D:\work off",
        }, program.Asked);
    }

    [Fact]
    public async Task l_fr19_a_setting_is_asked_of_its_distribution_alone()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("ubuntu"), Instance("zorin"));
        var options = model.Instances[1].Options;

        Assert.Equal(new[] { "Default user", "Command to run at start", "DSL writes /etc/hosts" }, options.Select(one => one.Title));
        Assert.Equal(new[] { true, true, false }, options.Select(one => one.IsText));
        Assert.True(options[2].IsOn);
        await options[0].SetTextAsync(" bo ");
        // What it already has is not asked for again.
        await options[0].SetTextAsync("ana");
        await options[0].SetTextAsync("");
        await options[1].SetTextAsync("");
        await options[2].SetOnAsync(false);

        Assert.Equal(new[]
        {
            "option zorin default-user bo", "option zorin default-user --reset", "option zorin boot-command ",
            "option zorin hosts-file off",
        }, program.Asked);
    }

    [Fact]
    public async Task l_fr11_a_distribution_without_a_default_user_offers_to_set_one_up()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("", "ubuntu", "running", false, Array.Empty<object>()), Instance("zorin"));

        // An empty command is a choice, and no user.
        Assert.Equal(new[] { true, false, false }, model.Instances[0].Options.Select(one => one.NeedsUser));
        Assert.DoesNotContain(model.Instances[1].Options, one => one.NeedsUser);
        await model.Instances[0].Options[0].SetUpUserAsync();
        Assert.Equal(new[] { "set-up-user ubuntu" }, program.Asked);

        // It was, in the terminal window.
        program.Say(false, Instance("ubuntu"), Instance("zorin"));
        Assert.False(model.Instances[0].Options[0].NeedsUser);
    }

    [Fact]
    public async Task l_fr10_another_distribution_is_made_the_default()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("ubuntu"), Instance("zorin"));

        Assert.Equal(new[] { true, false }, model.Instances.Select(one => one.IsDefault));
        await model.Instances[1].MakeDefaultAsync();

        Assert.Equal(new[] { "set-default zorin" }, program.Asked);
    }

    [Fact]
    public async Task l_fr20_a_ports_switch_and_number_are_asked_of_its_distribution_at_once()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("ubuntu", "running", false, Port(3000)), Instance("zorin", "running", false, Port(3000)));
        var port = model.Instances[1].Ports[0];

        await port.SetOpenAsync(false);
        await port.SetHostPortAsync(" 3001 ");
        // What it already has is not asked for again.
        await port.SetHostPortAsync("3000");

        Assert.Equal(new[] { "port zorin 3000 off", "port zorin 3000 on 3001" }, program.Asked);
    }

    [Fact]
    public async Task l_fr20_a_port_of_udp_has_its_own_row_beside_the_one_of_tcp()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("ubuntu", "running", false, Port(53), Port(53, udp: true)));
        var ports = model.Instances[0].Ports;

        Assert.Equal(new[] { "Port 53 (TCP)", "Port 53 (UDP)" }, ports.Select(port => port.Title));
        await ports[1].SetOpenAsync(false);
        await ports[1].SetHostPortAsync("5353");
        await ports[0].SetOpenAsync(false);

        Assert.Equal(new[] { "port ubuntu 53/udp off", "port ubuntu 53/udp on 5353", "port ubuntu 53 off" }, program.Asked);
        // A program that says nothing of it has ports of TCP.
        const string old = """{"port":53,"program":"","listening":false,"open":true,"host_port":53,"taken":false,"changeable":true}""";
        Assert.False(JsonSerializer.Deserialize<Port>(old)!.Udp);
    }

    [Theory]
    [InlineData("")]
    [InlineData("0")]
    [InlineData("65536")]
    [InlineData("80a")]
    [InlineData("-1")]
    public async Task l_fr20_a_number_that_is_no_port_is_refused_and_the_old_one_shown(string typed)
    {
        var (model, program) = Opened();
        program.Say(false, Instance("ubuntu", "running", false, Port(3000)));
        var port = model.Instances[0].Ports[0];
        var shownAgain = false;
        port.PropertyChanged += (_, _) => shownAgain = true;

        await port.SetHostPortAsync(typed);

        Assert.Empty(program.Asked);
        Assert.True(shownAgain);
        Assert.Equal("3000", port.HostPort);
        Assert.Equal("A port is a number from 1 to 65535.", model.Error);
    }

    [Fact]
    public async Task l_fr20_a_change_that_was_refused_is_said_and_the_switch_goes_back()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("ubuntu", "running", false, Port(3000)));
        program.Refuses = "no";
        var port = model.Instances[0].Ports[0];
        var shownAgain = false;
        port.PropertyChanged += (_, _) => shownAgain = true;

        await port.SetOpenAsync(false);

        Assert.True(shownAgain);
        Assert.True(port.IsOpen);
        Assert.Equal("no", model.Error);
        model.HasError = false;
        Assert.Null(model.Error);
    }

    [Fact]
    public void l_fr20_a_row_says_who_listens_and_that_the_hosts_port_is_taken()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("ubuntu", "running", false, Port(3000, "node"), Port(8000, "", false, 9000, true)));
        var ports = model.Instances[0].Ports;

        Assert.Equal("Used by node", ports[0].ProgramText);
        Assert.False(ports[0].IsTaken);
        // A changed port stays listed while its server is off.
        Assert.Equal("No server is using it now", ports[1].ProgramText);
        Assert.False(ports[1].IsOpen);
        Assert.True(ports[1].IsTaken);
        Assert.Contains("9000", ports[1].TakenText);
    }

    [Fact]
    public void l_fr20_a_row_stays_while_others_change_so_that_typing_goes_on()
    {
        var (model, program) = Opened();
        program.Say(false, Instance("ubuntu", "running", false, Port(3000)));
        var port = model.Instances[0].Ports[0];
        var shownAgain = false;
        port.PropertyChanged += (_, _) => shownAgain = true;

        program.Say(false, Instance("ubuntu", "running", false, Port(22, "sshd"), Port(3000)));

        Assert.Same(port, model.Instances[0].Ports[1]);
        Assert.False(shownAgain);
    }

    [Fact]
    public async Task l_fr17_the_app_checks_and_updates_only_when_it_is_asked()
    {
        var (model, program) = Opened();
        var update = Assert.Single(model.Updates);
        Assert.False(update.IsKnown);
        program.Say(false, Instance("ubuntu"));
        Assert.Equal("DSL 0.1.0", update.Title);
        Assert.False(update.HasDescription);
        Assert.Equal("Check for updates", update.Button);
        Assert.Empty(program.Asked);

        program.Answers = "{\"version\":\"0.1.0\",\"newer\":\"0.2.0\"}";
        await update.PressAsync();
        Assert.StartsWith("Version 0.2.0 is available.", update.Description);
        // Ubuntu runs, so the button says that it is shut down.
        Assert.Contains("shuts down", update.Description);
        Assert.Equal("Shut down and update", update.Button);
        program.Refuses = "no approval";
        await update.PressAsync();
        Assert.Equal("The update was not installed: no approval", update.Description);

        program.Refuses = null;
        program.Say(false, Instance("ubuntu", "stopped"));
        await update.PressAsync();
        Assert.Equal("Update", update.Button);
        await update.PressAsync();
        Assert.Equal(new[]
        {
            "update --check --json", "update --stop", "update --check --json", "update",
        }, program.Asked);

        // Another user's distributions run, which only the program knows.
        program.Answers = "{\"version\":\"0.1.0\",\"newer\":\"0.2.0\",\"stops\":true}";
        await update.PressAsync();
        Assert.Contains("shuts down", update.Description);
        Assert.Equal("Shut down and update", update.Button);
        await update.PressAsync();
        Assert.Equal("update --stop", program.Asked[^1]);

        program.Version = "0.2.0";
        program.Answers = "{\"version\":\"0.2.0\",\"newer\":null}";
        program.Say(false, Instance("ubuntu", "stopped"));
        Assert.Equal("DSL 0.2.0", update.Title);
        await update.PressAsync();
        Assert.Equal("This is the newest version.", update.Description);
    }

    [Fact]
    public void x_fr20_nothing_runs_for_a_window_that_is_not_seen()
    {
        var (model, program) = Opened();
        Assert.True(program.Followed);
        model.Rest();
        Assert.False(program.Followed);
        model.Follow();
        Assert.True(program.Followed);
    }

    [Fact]
    public void x_fr20_a_program_that_is_missing_or_does_not_answer_is_said()
    {
        var (model, program) = Opened();
        program.End("dsl.exe: not found");
        Assert.True(SpinWait.SpinUntil(() => model.IsMissing, TimeSpan.FromSeconds(10)));
        Assert.False(model.IsEmpty);

        model.Follow();
        program.Say(true, Instance("ubuntu", "stopped"));
        Assert.False(model.IsMissing);
        Assert.True(model.IsUnreachable);
    }

    [Fact]
    public void x_fr20_an_argument_with_spaces_and_backslashes_stays_one()
    {
        Assert.Equal(@"share ubuntu ""D:\my files\\"" on", CommandLine.Join(new[] { "share", "ubuntu", @"D:\my files\", "on" }));
        Assert.Equal(@"D:\work\ ""a\""b"" """"", CommandLine.Join(new[] { @"D:\work\", "a\"b", "" }));
    }
}
