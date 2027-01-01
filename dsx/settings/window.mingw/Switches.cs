using System.Windows.Automation;
using System.Windows.Automation.Peers;
using System.Windows.Automation.Provider;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Threading;
using Wpf.Ui.Controls;

namespace Dsx.Settings;

// The pages act on a switch's Click. WPF's own switches raise none when UI Automation turns
// them: the switch moves and nothing is saved. A screen reader, voice access and the like all
// turn a switch that way. The three below press the control instead, as the mouse and the
// keyboard do. They look the same as the ones they replace: each keeps that one's style.

/// <summary>A switch that does the same for a screen reader as for the mouse.</summary>
public class SettingSwitch : ToggleSwitch
{
    public SettingSwitch() => SetResourceReference(StyleProperty, typeof(ToggleSwitch));

    protected override AutomationPeer OnCreateAutomationPeer() => new SettingSwitchAutomationPeer(this, OnClick);
}

/// <summary>A check box that does the same for a screen reader as for the mouse.</summary>
public class SettingCheckBox : CheckBox
{
    public SettingCheckBox() => SetResourceReference(StyleProperty, typeof(CheckBox));

    protected override AutomationPeer OnCreateAutomationPeer() => new SettingCheckBoxAutomationPeer(this, OnClick);
}

/// <summary>A radio button that does the same for a screen reader as for the mouse.</summary>
public class SettingRadioButton : RadioButton
{
    public SettingRadioButton() => SetResourceReference(StyleProperty, typeof(RadioButton));

    protected override AutomationPeer OnCreateAutomationPeer() => new SettingRadioButtonAutomationPeer(this, OnClick);
}

/// <summary>A card that does something when pressed, with its name and its press for a screen
/// reader. WPF UI's own card has neither: UI Automation shows the texts on it and nothing to
/// press.</summary>
public class SettingCard : CardAction
{
    public SettingCard() => SetResourceReference(StyleProperty, typeof(CardAction));

    protected override AutomationPeer OnCreateAutomationPeer() => new SettingCardAutomationPeer(this, OnClick);
}

/// <summary>A press asked for through UI Automation. It runs after the call returns, as WPF's
/// own button does: what a press does may show a window that waits for the user.</summary>
internal static class AutomationPress
{
    internal static void Start(ButtonBase owner, Action click)
    {
        if (!owner.IsEnabled)
        {
            throw new ElementNotEnabledException();
        }
        owner.Dispatcher.BeginInvoke(DispatcherPriority.Input, () =>
        {
            if (owner.IsEnabled)
            {
                click();
            }
        });
    }

    internal static ToggleState State(ToggleButton owner) => owner.IsChecked switch
    {
        true => ToggleState.On,
        false => ToggleState.Off,
        null => ToggleState.Indeterminate,
    };
}

public sealed class SettingCardAutomationPeer : ButtonBaseAutomationPeer, IInvokeProvider
{
    private readonly Action _click;

    public SettingCardAutomationPeer(SettingCard owner, Action click) : base(owner) => _click = click;

    protected override string GetClassNameCore() => nameof(SettingCard);

    protected override AutomationControlType GetAutomationControlTypeCore() => AutomationControlType.Button;

    public override object? GetPattern(PatternInterface pattern) =>
        pattern == PatternInterface.Invoke ? this : base.GetPattern(pattern);

    void IInvokeProvider.Invoke() => AutomationPress.Start((ButtonBase)Owner, _click);
}

public sealed class SettingSwitchAutomationPeer : ToggleButtonAutomationPeer, IToggleProvider
{
    private readonly Action _click;

    public SettingSwitchAutomationPeer(SettingSwitch owner, Action click) : base(owner) => _click = click;

    void IToggleProvider.Toggle() => AutomationPress.Start((ToggleButton)Owner, _click);

    ToggleState IToggleProvider.ToggleState => AutomationPress.State((ToggleButton)Owner);
}

public sealed class SettingCheckBoxAutomationPeer : CheckBoxAutomationPeer, IToggleProvider
{
    private readonly Action _click;

    public SettingCheckBoxAutomationPeer(SettingCheckBox owner, Action click) : base(owner) => _click = click;

    void IToggleProvider.Toggle() => AutomationPress.Start((ToggleButton)Owner, _click);

    ToggleState IToggleProvider.ToggleState => AutomationPress.State((ToggleButton)Owner);
}

public sealed class SettingRadioButtonAutomationPeer : RadioButtonAutomationPeer, ISelectionItemProvider
{
    private readonly Action _click;

    public SettingRadioButtonAutomationPeer(SettingRadioButton owner, Action click) : base(owner) => _click = click;

    private ToggleButton Button => (ToggleButton)Owner;

    bool ISelectionItemProvider.IsSelected => Button.IsChecked == true;

    IRawElementProviderSimple? ISelectionItemProvider.SelectionContainer => null;

    void ISelectionItemProvider.Select()
    {
        if (Button.IsChecked == true && Button.IsEnabled)
        {
            return;
        }
        AutomationPress.Start(Button, _click);
    }

    // One of a group is always chosen, and only one: as WPF's own radio button has it.
    void ISelectionItemProvider.AddToSelection()
    {
        if (Button.IsChecked != true)
        {
            throw new InvalidOperationException("only one of the group can be chosen");
        }
    }

    void ISelectionItemProvider.RemoveFromSelection()
    {
        if (Button.IsChecked == true)
        {
            throw new InvalidOperationException("one of the group is always chosen");
        }
    }
}
