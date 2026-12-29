using Dsx.Setup;
using Xunit;

namespace Dsx.Setup.Tests;

/// <summary>When setup opens the subsystem's settings app: after a first installation that the user
/// saw, once it is usable, and as the user rather than with setup's own rights.</summary>
public class Fr1SetupSettingsOpeningTests
{
    [Fact]
    public void Fr1_a_first_installation_opens_the_settings_app()
    {
        Assert.Equal(
            SettingsOpening.Now,
            SettingsAfterSetup.Decide(fullScreens: true, installs: true, replaces: false, restartPending: false));
    }

    [Theory]
    // Quiet and passive installations show nobody anything.
    [InlineData(false, true, false)]
    // Repairing and uninstalling are no installation.
    [InlineData(true, false, false)]
    // An update of an installed subsystem.
    [InlineData(true, true, true)]
    public void Fr1_no_other_run_opens_it(bool fullScreens, bool installs, bool replaces)
    {
        foreach (var restartPending in new[] { false, true })
        {
            Assert.Equal(SettingsOpening.Never, SettingsAfterSetup.Decide(fullScreens, installs, replaces, restartPending));
        }
    }

    [Fact]
    public void Fr1_an_installation_that_waits_for_a_restart_opens_it_after_the_restart()
    {
        Assert.Equal(
            SettingsOpening.AfterRestart,
            SettingsAfterSetup.Decide(fullScreens: true, installs: true, replaces: false, restartPending: true));
    }

    [Fact]
    public void Fr1_an_elevated_setup_opens_it_through_the_shell_so_it_runs_as_the_user()
    {
        const string program = @"C:\Program Files\DSA\DsaSettings.exe";
        Assert.Equal((program, ""), SettingsAfterSetup.Command(program, elevated: false));
        Assert.Equal(("explorer.exe", "\"" + program + "\""), SettingsAfterSetup.Command(program, elevated: true));
    }
}
