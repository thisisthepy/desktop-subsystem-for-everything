using System.Windows;

namespace Dsx.Settings.Pages;

/// <summary>What the system is, and the versions of what runs it.</summary>
public partial class AboutPage : InstancePage
{
    public AboutPage()
    {
        InitializeComponent();
        AppVersion.Text = Shell.Version;
        Loaded += async (_, _) => KernelVersion.Text = await Instance.AskKernelAsync();
    }
}
