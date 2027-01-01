namespace Dsx.Settings.Core;

/// <summary>The space at a page's sides: 56 px in a wide window and 36 px in a narrow one, as
/// Windows' Settings app has it; 1008 px is WinUI's wide breakpoint.</summary>
public static class PageMargins
{
    public const double WideWindowWidth = 1008;

    public static double Side(double windowWidth) => windowWidth >= WideWindowWidth ? 56 : 36;
}
