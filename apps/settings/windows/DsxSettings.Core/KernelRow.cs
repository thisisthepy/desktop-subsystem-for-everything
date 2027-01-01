namespace Dsx.Settings.Core;

/// <summary>What the app does with a kind that is no more than its kernel yet.</summary>
public interface IKernels
{
    /// <summary>Whether there is an installer of it for this computer.</summary>
    bool IsOffered(KernelKind kind);

    bool IsInstalled(KernelKind kind);

    /// <summary>Opens the page that has its installer. Gives why it did not, or null.</summary>
    string? OpenPage();

    /// <summary>Starts its kernel in a terminal window. Gives why it did not, or null.</summary>
    string? Start(KernelKind kind);
}

/// <summary>A kind that has an installer of its own, and whose programs start its kernel and no
/// more.</summary>
public sealed class KernelRow : Shown
{
    private readonly KernelKind _kind;
    private readonly IKernels _kernels;
    private readonly ITextSource _text;
    private readonly Action<string> _failed;

    public KernelRow(KernelKind kind, IKernels kernels, ITextSource text, Action<string> failed)
    {
        _kind = kind;
        _kernels = kernels;
        _text = text;
        _failed = failed;
        IsOffered = kernels.IsOffered(kind);
        IsInstalled = kernels.IsInstalled(kind);
    }

    public string Title => _kind.Folder;

    /// <summary>What it opens, and how far that is today.</summary>
    public string About => _text.Get("About_" + _kind.Tag);
    public bool IsInstalled { get; private set; }

    /// <summary>There is an installer for this computer.</summary>
    public bool IsOffered { get; }

    /// <summary>Without an installer there is nothing to press.</summary>
    public bool CanPress => IsInstalled || IsOffered;

    /// <summary>What the button does, or that there is none.</summary>
    public string Detail => _text.Get(IsInstalled ? "Kernel_Installed" : IsOffered ? "Kernel_Offered" : "Kernel_None");

    public string Button => _text.Get(IsInstalled ? "Kernel_Start" : "Install");
    public string ButtonName => AccessibleText.ItemName(_text, Button, Title);

    /// <summary>Looks again whether it is installed: its installer is another program.</summary>
    internal void Look()
    {
        var now = _kernels.IsInstalled(_kind);
        if (now != IsInstalled)
        {
            IsInstalled = now;
            Changed();
        }
    }

    /// <summary>Does what the button says.</summary>
    public void Press()
    {
        if (Do() is { } why)
        {
            _failed(why);
        }
    }

    internal string? Do() => IsInstalled ? _kernels.Start(_kind) : _kernels.OpenPage();
}
