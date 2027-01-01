using System.ComponentModel;

namespace Dsx.Settings.Core;

/// <summary>Something the pages show, whose every value may have changed at once.</summary>
public abstract class Shown : INotifyPropertyChanged
{
    public event PropertyChangedEventHandler? PropertyChanged;

    /// <summary>Has the page read every value again.</summary>
    protected internal void Changed() => PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(string.Empty));
}
