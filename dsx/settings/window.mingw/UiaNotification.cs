using System.Reflection;
using System.Windows.Automation.Peers;

namespace Dsx.Settings;

/// <summary>UI Automation notifications, which a screen reader reads aloud. WPF has them from
/// .NET Framework 4.8.1; the apps are built for 4.8, so the method is found on the framework
/// they run on. Where it is missing (4.8 without the 4.8.1 update), nothing is sent and the
/// words are only on screen.</summary>
internal static class UiaNotification
{
    // Looked up once: the framework under a running process does not change.
    private static readonly MethodInfo? Raise = Find();

    /// <summary>Whether this framework sends notifications.</summary>
    public static bool Available => Raise is not null;

    /// <summary>Sends <paramref name="words"/> from <paramref name="peer"/>.
    /// <paramref name="kind"/> and <paramref name="processing"/> name members of
    /// AutomationNotificationKind and AutomationNotificationProcessing, such as
    /// "ActionCompleted" and "ImportantMostRecent".</summary>
    public static void Send(AutomationPeer peer, string kind, string processing, string words, string activityId)
    {
        if (Raise is null)
        {
            return;
        }
        var parameters = Raise.GetParameters();
        Raise.Invoke(peer, new object[]
        {
            Enum.Parse(parameters[0].ParameterType, kind),
            Enum.Parse(parameters[1].ParameterType, processing),
            words,
            activityId,
        });
    }

    private static MethodInfo? Find()
    {
        var method = typeof(AutomationPeer).GetMethod("RaiseNotificationEvent", BindingFlags.Public | BindingFlags.Instance);
        var parameters = method?.GetParameters();
        return parameters is { Length: 4 }
               && parameters[0].ParameterType.IsEnum
               && parameters[1].ParameterType.IsEnum
               && parameters[2].ParameterType == typeof(string)
               && parameters[3].ParameterType == typeof(string)
            ? method
            : null;
    }
}
