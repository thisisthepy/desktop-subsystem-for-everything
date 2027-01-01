namespace Dsx.Settings.Core;

/// <summary>What the settings app gives back to Windows after something in its window changes.
/// A page that is left leaves its controls and their data to the garbage collector; the window
/// stays on screen, so only the heap is compacted. A minimised or hidden window draws nothing
/// until it comes back, so its working set goes back to Windows as well; the pages it touches
/// again come back on use.</summary>
public enum WindowChange
{
    PageLeft,
    Minimized,
    Hidden,
    Restored,
    /// <summary>A page has polled <see cref="PollCompaction.Every"/> times since the last
    /// compaction.</summary>
    Polled,
}

public readonly record struct MemoryTrim(bool CompactHeap, bool EmptyWorkingSet)
{
    public static MemoryTrim After(WindowChange change) => change switch
    {
        WindowChange.PageLeft or WindowChange.Polled => new(CompactHeap: true, EmptyWorkingSet: false),
        WindowChange.Minimized or WindowChange.Hidden => new(CompactHeap: true, EmptyWorkingSet: true),
        _ => new(CompactHeap: false, EmptyWorkingSet: false),
    };
}

/// <summary>When a page that stays open compacts the heap. Each poll allocates its answer and
/// the rows built from it; what outlives a young collection reaches the oldest generation,
/// which a window that stays on one page never collects. A dump of a window left on one page
/// for an hour held 10 MB of dead objects in a 23 MB heap. A compaction after every
/// <see cref="Every"/> polls of the service's news, or every <see cref="EveryLive"/> reports of a
/// live page (<see cref="LiveFollow"/>; a minute of <c>dsa memory --watch</c>, which reads once a
/// second), takes a few milliseconds on a heap this small.</summary>
public sealed class PollCompaction
{
    public const int Every = 12;

    /// <summary>A minute of a live page's reads.</summary>
    public const int EveryLive = 60;

    private readonly int _every;
    private int _polls;

    public PollCompaction(int every = Every)
    {
        _every = every;
    }

    /// <summary>Counts a finished poll. True when the heap is due a compaction now.</summary>
    public bool Polled()
    {
        _polls++;
        if (_polls < _every)
        {
            return false;
        }
        _polls = 0;
        return true;
    }
}

/// <summary>Lets at most one trim of the settings app's memory wait at a time. The window asks
/// for one when it is minimised, hidden or leaves a page; asks that come while one waits are
/// folded into it, and the run does the most any of them asked for. Each ask used to queue a
/// run of its own, so a burst of window changes queued a burst of full garbage collections.</summary>
public sealed class TrimQueue
{
    private MemoryTrim? _pending;

    /// <summary>Adds <paramref name="change"/>'s trim. True when the caller should queue a run;
    /// false when a run already waits, which now covers this one too, or there is nothing to do.</summary>
    public bool Request(WindowChange change)
    {
        var trim = MemoryTrim.After(change);
        if (!trim.CompactHeap && !trim.EmptyWorkingSet)
        {
            return false;
        }
        if (_pending is { } waiting)
        {
            _pending = new MemoryTrim(waiting.CompactHeap || trim.CompactHeap,
                waiting.EmptyWorkingSet || trim.EmptyWorkingSet);
            return false;
        }
        _pending = trim;
        return true;
    }

    /// <summary>The trim to do now, which empties the queue.</summary>
    public MemoryTrim Take()
    {
        var trim = _pending ?? new MemoryTrim(false, false);
        _pending = null;
        return trim;
    }
}
