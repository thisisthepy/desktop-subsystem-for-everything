using System.Runtime;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Threading;
using Dsx.Settings.Core;

namespace Dsx.Settings;

/// <summary>Gives memory back to Windows when the window is minimised or hidden, and compacts
/// the heap after a page is left (<see cref="MemoryTrim"/>). The work waits until the window
/// is idle, so a page change is drawn first.</summary>
internal static class WorkingSetTrim
{
    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetProcessWorkingSetSize(IntPtr process, IntPtr minimum, IntPtr maximum);

    [DllImport("kernel32.dll")]
    private static extern IntPtr GetCurrentProcess();

    public static void Attach(Window window)
    {
        window.StateChanged += (_, _) =>
        {
            if (window.WindowState == WindowState.Minimized)
            {
                Later(window.Dispatcher, WindowChange.Minimized);
            }
        };
        window.IsVisibleChanged += (_, e) =>
        {
            if (e.NewValue is false)
            {
                Later(window.Dispatcher, WindowChange.Hidden);
            }
        };
    }

    public static void PageLeft(Window window) => Later(window.Dispatcher, WindowChange.PageLeft);

    /// <summary>A page that stays open has polled long enough to be due a compaction
    /// (<see cref="PollCompaction"/>).</summary>
    public static void Polled(Dispatcher dispatcher) => Later(dispatcher, WindowChange.Polled);

    // One trim waits at a time: a burst of window changes folds into it rather than queueing
    // a full garbage collection for each change.
    private static readonly TrimQueue Queue = new();

    private static void Later(Dispatcher dispatcher, WindowChange change)
    {
        if (Queue.Request(change))
        {
            dispatcher.BeginInvoke(DispatcherPriority.ApplicationIdle, () => Apply(Queue.Take()));
        }
    }

    private static void Apply(MemoryTrim trim)
    {
        if (trim.CompactHeap)
        {
            GCSettings.LargeObjectHeapCompactionMode = GCLargeObjectHeapCompactionMode.CompactOnce;
            GC.Collect(GC.MaxGeneration, GCCollectionMode.Forced, blocking: true, compacting: true);
            GC.WaitForPendingFinalizers();
            GC.Collect(GC.MaxGeneration, GCCollectionMode.Forced, blocking: true, compacting: true);
        }
        if (trim.EmptyWorkingSet)
        {
            // -1 and -1 take every page out of the working set; Windows keeps them on the
            // standby list, so coming back costs soft faults, not reads from disk.
            SetProcessWorkingSetSize(GetCurrentProcess(), new IntPtr(-1), new IntPtr(-1));
        }
    }
}
