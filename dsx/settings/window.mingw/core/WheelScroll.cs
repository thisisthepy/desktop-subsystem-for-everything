namespace Dsx.Settings.Core;

/// <summary>
/// How far a scroll viewer moves for one wheel message, and whether it moves at all.
///
/// WPF's <c>ScrollViewer</c> moves a fixed three lines for every wheel message whatever its
/// delta. A precision touchpad sends many messages with small deltas, so a small finger
/// movement jumped far and looked jerky. Here the distance follows the delta in proportion: a
/// mouse wheel notch (120) moves 48 DIPs, three lines of 16 DIPs as before, and a touchpad
/// message of 12 moves 4.8 DIPs.
///
/// A viewer that cannot move in the wheel's direction does not take the message, so the viewer
/// around it can. That keeps a short list inside a page from trapping the wheel at its ends.
/// </summary>
public static class WheelScroll
{
    /// <summary>The wheel delta Windows sends for one notch of a mouse wheel.</summary>
    public const int NotchDelta = 120;

    /// <summary>DIPs moved per unit of wheel delta: three 16 DIP lines per notch.</summary>
    public const double DipsPerDelta = 3 * 16.0 / NotchDelta;

    /// <summary>The offset after a wheel message of <paramref name="delta"/> (positive is up
    /// or left, as Windows reports it), kept inside 0 and <paramref name="maxOffset"/>.</summary>
    public static double Apply(double offset, double maxOffset, int delta)
    {
        var next = offset - delta * DipsPerDelta;
        if (next < 0)
        {
            return 0;
        }
        return next > maxOffset ? Math.Max(0, maxOffset) : next;
    }

    /// <summary>Whether a viewer at <paramref name="offset"/> of <paramref name="maxOffset"/>
    /// can move in the direction of <paramref name="delta"/>. If it cannot, the message belongs
    /// to the viewer around it.</summary>
    public static bool CanMove(double offset, double maxOffset, int delta)
    {
        if (maxOffset <= 0 || delta == 0)
        {
            return false;
        }
        return delta > 0 ? offset > 0 : offset < maxOffset;
    }
}
