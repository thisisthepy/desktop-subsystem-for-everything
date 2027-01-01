/* The guest's screen: a display driver whose monitor is what the kernel's process says it is.
 *
 * It is of the kind that Windows has for a display without a processor for graphics (a kernel mode display-only driver).
 * Windows draws everything itself then, and hands the picture over in ordinary memory with which parts of it are new. This
 * one tells the process that runs the kernel of them, by one instruction, and the process reads them where they are. So
 * nothing is copied in the guest, nobody asks whether there is something new, and nothing waits for an interrupt.
 */

#include <ntddk.h>
#include <dispmprt.h>

/* What the process is asked for. The numbers are those of kernel/nt/src/screen.rs. */
#define ASK_ABOUT 0
#define ASK_MODE 1
#define ASK_SHOWN 2
#define ASK_PARTS 3
#define ASK_REFUSED 4
#define ASK_STEP 5

/* How far the driver came, which ASK_STEP tells with what came of it. */
#define STEP_BEGAN 0
#define STEP_KNOWN 1
#define STEP_TAKEN 2
#define STEP_ADDED 3
#define STEP_STARTED 4
#define STEP_STOPPED 5
#define STEP_CHECKED 6
#define STEP_CHILDREN 7
#define STEP_CONNECTED 8
#define STEP_DESCRIBED 9
#define STEP_MONITOR 10
#define STEP_ASKED 11
#define STEP_RECOMMENDED 12
#define STEP_MODES 13
#define STEP_CHOSEN 14
#define STEP_VISIBLE 15
#define STEP_PATH 16
#define STEP_POWER 17
#define STEP_PRESENTED 18

/* What it is asked with, and 0 for what it did. */
ULONG DswAskScreen(ULONG64 What, ULONG64 One, ULONG64 Other, PVOID Memory);

/* Where this file is in memory: the linker's own name for it. */
extern const UCHAR __ImageBase[];

/* What Windows says of how it looks at signatures. The kit has these for programs only (winternl.h). */
#define CODE_INTEGRITY 103
typedef struct _INTEGRITY {
    ULONG Length;
    ULONG Options;
} INTEGRITY;
NTSYSAPI NTSTATUS NTAPI ZwQuerySystemInformation(ULONG What, PVOID Into, ULONG Length, PULONG Needed);

/* Has the process know what came of a step, with a number that says more of it, and gives back what came of it. These are
 * steps of a start and of a change of what is shown, none of a picture. */
static NTSTATUS
ToldOf(_In_ ULONG Step, _In_ ULONG More, _In_ NTSTATUS Status)
{
    (VOID)DswAskScreen(ASK_STEP, Step, ((ULONG64)More << 32) | (ULONG)Status, (PVOID)__ImageBase);
    return Status;
}

static NTSTATUS
Told(_In_ ULONG Step, _In_ NTSTATUS Status)
{
    return ToldOf(Step, 0, Status);
}

#define TAG 'sWSD'
#define SOURCE 0
#define TARGET 0
#define BYTES 4
/* How many parts are told of at once. More of them are told of in turn. */
#define PARTS 16

typedef struct _ABOUT {
    ULONG Width;
    ULONG Height;
} ABOUT, *PABOUT;

/* New parts of a picture. */
typedef struct _NEW_PARTS {
    /* Where its first line begins, and how far it is from one line to the next. */
    ULONG64 Picture;
    ULONG Pitch;
    ULONG Count;
    RECT Parts[PARTS];
} NEW_PARTS, *PNEW_PARTS;

typedef struct _SCREEN {
    DXGKRNL_INTERFACE Dxgk;
    /* What the monitor shows, all of it. */
    ABOUT About;
    /* What Windows shows now. Nothing while there is no width. */
    ULONG Width;
    ULONG Height;
    /* Whether a picture came already. */
    BOOLEAN HasPicture;
} SCREEN, *PSCREEN;

DRIVER_INITIALIZE DriverEntry;
DXGKDDI_ADD_DEVICE ScreenAdd;
DXGKDDI_START_DEVICE ScreenStart;
DXGKDDI_STOP_DEVICE ScreenStop;
DXGKDDI_REMOVE_DEVICE ScreenRemove;
DXGKDDI_RESET_DEVICE ScreenReset;
DXGKDDI_DISPATCH_IO_REQUEST ScreenIo;
DXGKDDI_INTERRUPT_ROUTINE ScreenInterrupt;
DXGKDDI_DPC_ROUTINE ScreenDpc;
DXGKDDI_QUERY_CHILD_RELATIONS ScreenChildren;
DXGKDDI_QUERY_CHILD_STATUS ScreenChildStatus;
DXGKDDI_QUERY_DEVICE_DESCRIPTOR ScreenDescriptor;
DXGKDDI_SET_POWER_STATE ScreenPower;
DXGKDDI_UNLOAD ScreenUnload;
DXGKDDI_QUERYADAPTERINFO ScreenAbout;
DXGKDDI_SETPOINTERPOSITION ScreenPointer;
DXGKDDI_SETPOINTERSHAPE ScreenPointerShape;
DXGKDDI_ISSUPPORTEDVIDPN ScreenIsSupported;
DXGKDDI_RECOMMENDFUNCTIONALVIDPN ScreenRecommend;
DXGKDDI_ENUMVIDPNCOFUNCMODALITY ScreenModes;
DXGKDDI_SETVIDPNSOURCEVISIBILITY ScreenVisible;
DXGKDDI_COMMITVIDPN ScreenCommit;
DXGKDDI_UPDATEACTIVEVIDPNPRESENTPATH ScreenPath;
DXGKDDI_RECOMMENDMONITORMODES ScreenMonitorModes;
DXGKDDI_QUERYVIDPNHWCAPABILITY ScreenHardware;
DXGKDDI_PRESENTDISPLAYONLY ScreenPresent;
DXGKDDI_STOP_DEVICE_AND_RELEASE_POST_DISPLAY_OWNERSHIP ScreenStopAndRelease;
DXGKDDI_SYSTEM_DISPLAY_ENABLE ScreenOfSystem;
DXGKDDI_SYSTEM_DISPLAY_WRITE ScreenOfSystemWrite;

NTSTATUS
ScreenAdd(IN_CONST_PDEVICE_OBJECT Device, OUT_PPVOID Context)
{
    PSCREEN screen;

    UNREFERENCED_PARAMETER(Device);

    *Context = NULL;
    screen = ExAllocatePool2(POOL_FLAG_NON_PAGED, sizeof(*screen), TAG);
    if (screen == NULL) {
        return Told(STEP_ADDED, STATUS_NO_MEMORY);
    }
    *Context = screen;
    return Told(STEP_ADDED, STATUS_SUCCESS);
}

NTSTATUS
ScreenRemove(IN_CONST_PVOID Context)
{
    if (Context != NULL) {
        ExFreePoolWithTag(Context, TAG);
    }
    return STATUS_SUCCESS;
}

NTSTATUS
ScreenStart(
    IN_CONST_PVOID Context,
    IN_PDXGK_START_INFO Info,
    IN_PDXGKRNL_INTERFACE Interface,
    OUT_PULONG Sources,
    OUT_PULONG Children)
{
    PSCREEN screen = Context;

    UNREFERENCED_PARAMETER(Info);

    *Sources = 0;
    *Children = 0;
    RtlCopyMemory(&screen->Dxgk, Interface, min(sizeof(screen->Dxgk), Interface->Size));
    if (DswAskScreen(ASK_ABOUT, 0, sizeof(screen->About), &screen->About) != 0 || screen->About.Width == 0 ||
        screen->About.Height == 0) {
        return Told(STEP_STARTED, STATUS_NO_SUCH_DEVICE);
    }
    *Sources = 1;
    *Children = 1;
    return Told(STEP_STARTED, STATUS_SUCCESS);
}

/* Has the process know that nothing is shown any more. */
static VOID
Nothing(_Inout_ PSCREEN Screen)
{
    if (Screen->Width != 0) {
        Screen->Width = 0;
        Screen->Height = 0;
        (VOID)DswAskScreen(ASK_MODE, 0, 0, NULL);
    }
}

NTSTATUS
ScreenStop(IN_CONST_PVOID Context)
{
    Nothing(Context);
    return Told(STEP_STOPPED, STATUS_SUCCESS);
}

VOID
ScreenReset(IN_CONST_PVOID Context)
{
    UNREFERENCED_PARAMETER(Context);
}

NTSTATUS
ScreenIo(IN_CONST_PVOID Context, IN_ULONG Source, IN_PVIDEO_REQUEST_PACKET Packet)
{
    UNREFERENCED_PARAMETER(Context);
    UNREFERENCED_PARAMETER(Source);
    UNREFERENCED_PARAMETER(Packet);
    return STATUS_NOT_SUPPORTED;
}

BOOLEAN
ScreenInterrupt(IN_CONST_PVOID Context, IN_ULONG Message)
{
    UNREFERENCED_PARAMETER(Context);
    UNREFERENCED_PARAMETER(Message);
    return FALSE;
}

VOID
ScreenDpc(IN_CONST_PVOID Context)
{
    UNREFERENCED_PARAMETER(Context);
}

NTSTATUS
ScreenChildren(
    IN_CONST_PVOID Context,
    _Inout_updates_bytes_(Length) PDXGK_CHILD_DESCRIPTOR Relations,
    _In_ ULONG Length)
{
    UNREFERENCED_PARAMETER(Context);

    /* One, and behind it an empty one that ends the list. */
    if (Length < 2 * sizeof(*Relations)) {
        return Told(STEP_CHILDREN, STATUS_BUFFER_TOO_SMALL);
    }
    Relations->ChildDeviceType = TypeVideoOutput;
    Relations->ChildCapabilities.HpdAwareness = HpdAwarenessInterruptible;
    Relations->ChildCapabilities.Type.VideoOutput.InterfaceTechnology = D3DKMDT_VOT_OTHER;
    Relations->ChildCapabilities.Type.VideoOutput.MonitorOrientationAwareness = D3DKMDT_MOA_NONE;
    Relations->ChildCapabilities.Type.VideoOutput.SupportsSdtvModes = FALSE;
    Relations->AcpiUid = 0;
    Relations->ChildUid = TARGET;
    return Told(STEP_CHILDREN, STATUS_SUCCESS);
}

NTSTATUS
ScreenChildStatus(IN_CONST_PVOID Context, INOUT_PDXGK_CHILD_STATUS Status, IN_BOOLEAN IsQuiet)
{
    UNREFERENCED_PARAMETER(Context);
    UNREFERENCED_PARAMETER(IsQuiet);

    if (Status->ChildUid != TARGET || Status->Type != StatusConnection) {
        return ToldOf(STEP_CONNECTED, Status->Type, STATUS_NOT_SUPPORTED);
    }
    Status->HotPlug.Connected = TRUE;
    return ToldOf(STEP_CONNECTED, Status->Type, STATUS_SUCCESS);
}

NTSTATUS
ScreenDescriptor(IN_CONST_PVOID Context, IN_ULONG Child, INOUT_PDXGK_DEVICE_DESCRIPTOR Descriptor)
{
    UNREFERENCED_PARAMETER(Context);
    UNREFERENCED_PARAMETER(Child);
    UNREFERENCED_PARAMETER(Descriptor);
    /* The monitor has none. What it can show is told when Windows asks for its modes. */
    return Told(STEP_DESCRIBED, STATUS_GRAPHICS_CHILD_DESCRIPTOR_NOT_SUPPORTED);
}

NTSTATUS
ScreenPower(IN_CONST_PVOID Context, IN_ULONG Device, IN_DEVICE_POWER_STATE State, IN_POWER_ACTION Action)
{
    UNREFERENCED_PARAMETER(Context);
    UNREFERENCED_PARAMETER(Device);
    UNREFERENCED_PARAMETER(Action);
    return ToldOf(STEP_POWER, State, STATUS_SUCCESS);
}

VOID
ScreenUnload(VOID)
{
}

NTSTATUS
APIENTRY
ScreenAbout(IN_CONST_HANDLE Adapter, IN_CONST_PDXGKARG_QUERYADAPTERINFO Asked)
{
    DXGK_DRIVERCAPS *caps;
    DXGK_DISPLAY_DRIVERCAPS_EXTENSION *more;

    UNREFERENCED_PARAMETER(Adapter);

    if (Asked->Type == DXGKQAITYPE_DISPLAY_DRIVERCAPS_EXTENSION) {
        if (Asked->OutputDataSize < sizeof(*more)) {
            return STATUS_BUFFER_TOO_SMALL;
        }
        /* Windows may show a picture of another size than the monitor has: it stretches it itself. */
        more = Asked->pOutputData;
        RtlZeroMemory(more, Asked->OutputDataSize);
        more->VirtualModeSupport = 1;
        return STATUS_SUCCESS;
    }
    if (Asked->Type != DXGKQAITYPE_DRIVERCAPS) {
        (VOID)DswAskScreen(ASK_REFUSED, Asked->Type, 0, NULL);
        return STATUS_NOT_SUPPORTED;
    }
    if (Asked->OutputDataSize < sizeof(*caps)) {
        return STATUS_BUFFER_TOO_SMALL;
    }
    /* No pointer of its own, so that Windows draws it into the picture. */
    caps = Asked->pOutputData;
    RtlZeroMemory(caps, sizeof(*caps));
    caps->WDDMVersion = DXGKDDI_WDDMv1_2;
    caps->HighestAcceptableAddress.QuadPart = -1;
    /* There is nothing of the oldest displays here. */
    caps->SupportNonVGA = TRUE;
    return STATUS_SUCCESS;
}

NTSTATUS
APIENTRY
ScreenPointer(IN_CONST_HANDLE Adapter, IN_CONST_PDXGKARG_SETPOINTERPOSITION Position)
{
    UNREFERENCED_PARAMETER(Adapter);
    /* Windows says also that there is none to show. */
    return Position->Flags.Visible ? STATUS_UNSUCCESSFUL : STATUS_SUCCESS;
}

NTSTATUS
APIENTRY
ScreenPointerShape(IN_CONST_HANDLE Adapter, IN_CONST_PDXGKARG_SETPOINTERSHAPE Shape)
{
    UNREFERENCED_PARAMETER(Adapter);
    UNREFERENCED_PARAMETER(Shape);
    return STATUS_NOT_IMPLEMENTED;
}

NTSTATUS
APIENTRY
ScreenIsSupported(IN_CONST_HANDLE Adapter, INOUT_PDXGKARG_ISSUPPORTEDVIDPN Asked)
{
    UNREFERENCED_PARAMETER(Adapter);
    /* With one picture and one monitor there is only one way to put them together. */
    Asked->IsVidPnSupported = TRUE;
    return ToldOf(STEP_ASKED, Asked->hDesiredVidPn != 0, STATUS_SUCCESS);
}

NTSTATUS
APIENTRY
ScreenRecommend(IN_CONST_HANDLE Adapter, IN_CONST_PDXGKARG_RECOMMENDFUNCTIONALVIDPN_CONST Asked)
{
    UNREFERENCED_PARAMETER(Adapter);
    UNREFERENCED_PARAMETER(Asked);
    return Told(STEP_RECOMMENDED, STATUS_GRAPHICS_NO_RECOMMENDED_FUNCTIONAL_VIDPN);
}

/* The signal of the monitor. There is none, so it has a size and no frequency: Windows refuses a target's mode with one
 * that it did not work out itself (STATUS_GRAPHICS_INVALID_FREQUENCY). */
static VOID
SignalOf(_In_ const SCREEN *Screen, _Out_ D3DKMDT_VIDEO_SIGNAL_INFO *Into)
{
    RtlZeroMemory(Into, sizeof(*Into));
    Into->VideoStandard = D3DKMDT_VSS_OTHER;
    Into->TotalSize.cx = Screen->About.Width;
    Into->TotalSize.cy = Screen->About.Height;
    Into->ActiveSize = Into->TotalSize;
    Into->VSyncFreq.Numerator = D3DKMDT_FREQUENCY_NOTSPECIFIED;
    Into->VSyncFreq.Denominator = D3DKMDT_FREQUENCY_NOTSPECIFIED;
    Into->HSyncFreq.Numerator = D3DKMDT_FREQUENCY_NOTSPECIFIED;
    Into->HSyncFreq.Denominator = D3DKMDT_FREQUENCY_NOTSPECIFIED;
    Into->PixelRate = D3DKMDT_FREQUENCY_NOTSPECIFIED;
    Into->ScanLineOrdering = D3DDDI_VSSLO_PROGRESSIVE;
}

/* Says which pictures there can be, unless one was chosen already. */
static NTSTATUS
AddSourceModes(_In_ const SCREEN *Screen, _In_ D3DKMDT_HVIDPN VidPn, _In_ const DXGK_VIDPN_INTERFACE *Interface)
{
    const DXGK_VIDPNSOURCEMODESET_INTERFACE *modes = NULL;
    const D3DKMDT_VIDPN_SOURCE_MODE *chosen = NULL;
    D3DKMDT_VIDPN_SOURCE_MODE *mode = NULL;
    D3DKMDT_HVIDPNSOURCEMODESET set = 0;
    NTSTATUS status;

    status = Interface->pfnAcquireSourceModeSet(VidPn, SOURCE, &set, &modes);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    status = modes->pfnAcquirePinnedModeInfo(set, &chosen);
    if (chosen != NULL) {
        (VOID)modes->pfnReleaseModeInfo(set, chosen);
    }
    (VOID)Interface->pfnReleaseSourceModeSet(VidPn, set);
    if (!NT_SUCCESS(status) || chosen != NULL) {
        return status;
    }

    status = Interface->pfnCreateNewSourceModeSet(VidPn, SOURCE, &set, &modes);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    status = modes->pfnCreateNewModeInfo(set, &mode);
    if (NT_SUCCESS(status)) {
        /* Its number is Windows' own, so not all of it is overwritten. */
        mode->Type = D3DKMDT_RMT_GRAPHICS;
        mode->Format.Graphics.PrimSurfSize.cx = Screen->About.Width;
        mode->Format.Graphics.PrimSurfSize.cy = Screen->About.Height;
        mode->Format.Graphics.VisibleRegionSize = mode->Format.Graphics.PrimSurfSize;
        mode->Format.Graphics.Stride = BYTES * Screen->About.Width;
        mode->Format.Graphics.PixelFormat = D3DDDIFMT_A8R8G8B8;
        mode->Format.Graphics.ColorBasis = D3DKMDT_CB_SCRGB;
        mode->Format.Graphics.PixelValueAccessMode = D3DKMDT_PVAM_DIRECT;
        status = modes->pfnAddMode(set, mode);
        if (!NT_SUCCESS(status)) {
            (VOID)modes->pfnReleaseModeInfo(set, mode);
        }
    }
    if (NT_SUCCESS(status)) {
        status = Interface->pfnAssignSourceModeSet(VidPn, SOURCE, set);
    }
    if (!NT_SUCCESS(status)) {
        (VOID)Interface->pfnReleaseSourceModeSet(VidPn, set);
    }
    return status;
}

/* Says which signals the monitor can get, unless one was chosen already. */
static NTSTATUS
AddTargetModes(_In_ const SCREEN *Screen, _In_ D3DKMDT_HVIDPN VidPn, _In_ const DXGK_VIDPN_INTERFACE *Interface)
{
    const DXGK_VIDPNTARGETMODESET_INTERFACE *modes = NULL;
    const D3DKMDT_VIDPN_TARGET_MODE *chosen = NULL;
    D3DKMDT_VIDPN_TARGET_MODE *mode = NULL;
    D3DKMDT_HVIDPNTARGETMODESET set = 0;
    NTSTATUS status;

    status = Interface->pfnAcquireTargetModeSet(VidPn, TARGET, &set, &modes);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    status = modes->pfnAcquirePinnedModeInfo(set, &chosen);
    if (chosen != NULL) {
        (VOID)modes->pfnReleaseModeInfo(set, chosen);
    }
    (VOID)Interface->pfnReleaseTargetModeSet(VidPn, set);
    if (!NT_SUCCESS(status) || chosen != NULL) {
        return status;
    }

    status = Interface->pfnCreateNewTargetModeSet(VidPn, TARGET, &set, &modes);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    status = modes->pfnCreateNewModeInfo(set, &mode);
    if (NT_SUCCESS(status)) {
        SignalOf(Screen, &mode->VideoSignalInfo);
        mode->Preference = D3DKMDT_MP_PREFERRED;
        status = modes->pfnAddMode(set, mode);
        if (!NT_SUCCESS(status)) {
            (VOID)modes->pfnReleaseModeInfo(set, mode);
        }
    }
    if (NT_SUCCESS(status)) {
        status = Interface->pfnAssignTargetModeSet(VidPn, TARGET, set);
    }
    if (!NT_SUCCESS(status)) {
        (VOID)Interface->pfnReleaseTargetModeSet(VidPn, set);
    }
    return status;
}

/* Says for the way from the picture to the monitor, where nothing was chosen, that it goes over as it is. */
static NTSTATUS
AddPath(
    _In_ D3DKMDT_HVIDPNTOPOLOGY Topology,
    _In_ const DXGK_VIDPNTOPOLOGY_INTERFACE *Interface,
    _In_ const D3DKMDT_VIDPN_PRESENT_PATH *Known,
    _In_ D3DKMDT_ENUMCOFUNCMODALITY_PIVOT_TYPE Kept)
{
    D3DKMDT_VIDPN_PRESENT_PATH path = *Known;
    BOOLEAN is_new = FALSE;

    if (Kept != D3DKMDT_EPT_SCALING && path.ContentTransformation.Scaling == D3DKMDT_VPPS_UNPINNED) {
        RtlZeroMemory(&path.ContentTransformation.ScalingSupport, sizeof(path.ContentTransformation.ScalingSupport));
        path.ContentTransformation.ScalingSupport.Identity = 1;
        is_new = TRUE;
    }
    if (Kept != D3DKMDT_EPT_ROTATION && path.ContentTransformation.Rotation == D3DKMDT_VPPR_UNPINNED) {
        RtlZeroMemory(&path.ContentTransformation.RotationSupport, sizeof(path.ContentTransformation.RotationSupport));
        path.ContentTransformation.RotationSupport.Identity = 1;
        /* Beside the turn itself Windows asks by how much a path is turned from others, and none is an answer too. */
        path.ContentTransformation.RotationSupport.Offset0 = 1;
        is_new = TRUE;
    }
    return is_new ? Interface->pfnUpdatePathSupportInfo(Topology, &path) : STATUS_SUCCESS;
}

/* Says what can be shown beside what was chosen already. `Where` is how far it came: 1 to 3 for what Windows has, 4 for the
 * pictures, 5 for the signals, 6 for the way between them, and 0 for all of it. */
static NTSTATUS
Modes(_In_ PSCREEN screen, _In_ const DXGKARG_ENUMVIDPNCOFUNCMODALITY *Asked, _Out_ ULONG *Where)
{
    const DXGK_VIDPN_INTERFACE *vidpn = NULL;
    const DXGK_VIDPNTOPOLOGY_INTERFACE *paths = NULL;
    const D3DKMDT_VIDPN_PRESENT_PATH *path = NULL;
    D3DKMDT_HVIDPNTOPOLOGY topology = 0;
    NTSTATUS status;

    *Where = 1;
    status = screen->Dxgk.DxgkCbQueryVidPnInterface(Asked->hConstrainingVidPn, DXGK_VIDPN_INTERFACE_VERSION_V1, &vidpn);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    *Where = 2;
    status = vidpn->pfnGetTopology(Asked->hConstrainingVidPn, &topology, &paths);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    /* There is one picture and one monitor, so there is one way at the most. */
    *Where = 3;
    status = paths->pfnAcquireFirstPathInfo(topology, &path);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    if (path == NULL) {
        return STATUS_SUCCESS;
    }
    status = STATUS_SUCCESS;
    *Where = 4;
    if (Asked->EnumPivotType != D3DKMDT_EPT_VIDPNSOURCE) {
        status = AddSourceModes(screen, Asked->hConstrainingVidPn, vidpn);
    }
    if (NT_SUCCESS(status) && Asked->EnumPivotType != D3DKMDT_EPT_VIDPNTARGET) {
        *Where = 5;
        status = AddTargetModes(screen, Asked->hConstrainingVidPn, vidpn);
    }
    if (NT_SUCCESS(status)) {
        *Where = 6;
        status = AddPath(topology, paths, path, Asked->EnumPivotType);
    }
    (VOID)paths->pfnReleasePathInfo(topology, path);
    if (NT_SUCCESS(status)) {
        *Where = 0;
    }
    /* Some answers say more than that it was done, and Windows wants no more here. */
    return NT_SUCCESS(status) ? STATUS_SUCCESS : status;
}

NTSTATUS
APIENTRY
ScreenModes(IN_CONST_HANDLE Adapter, IN_CONST_PDXGKARG_ENUMVIDPNCOFUNCMODALITY_CONST Asked)
{
    ULONG where;
    NTSTATUS status = Modes(Adapter, Asked, &where);

    return ToldOf(STEP_MODES, (where << 8) | (ULONG)Asked->EnumPivotType, status);
}

NTSTATUS
APIENTRY
ScreenVisible(IN_CONST_HANDLE Adapter, IN_CONST_PDXGKARG_SETVIDPNSOURCEVISIBILITY Asked)
{
    UNREFERENCED_PARAMETER(Adapter);
    (VOID)DswAskScreen(ASK_SHOWN, Asked->Visible ? 1 : 0, 0, NULL);
    return ToldOf(STEP_VISIBLE, Asked->Visible ? 1 : 0, STATUS_SUCCESS);
}

/* Shows from here on what was chosen. `Paths` is how many ways to a monitor there are in it. */
static NTSTATUS
Chosen(_In_ PSCREEN screen, _In_ const DXGKARG_COMMITVIDPN *Asked, _Out_ ULONG *Paths)
{
    const DXGK_VIDPN_INTERFACE *vidpn = NULL;
    const DXGK_VIDPNTOPOLOGY_INTERFACE *paths = NULL;
    const DXGK_VIDPNSOURCEMODESET_INTERFACE *modes = NULL;
    const D3DKMDT_VIDPN_SOURCE_MODE *chosen = NULL;
    D3DKMDT_HVIDPNTOPOLOGY topology = 0;
    D3DKMDT_HVIDPNSOURCEMODESET set = 0;
    SIZE_T count = 0;
    NTSTATUS status;

    *Paths = 0;
    if (Asked->Flags.PathPoweredOff) {
        Nothing(screen);
        return STATUS_SUCCESS;
    }
    status = screen->Dxgk.DxgkCbQueryVidPnInterface(Asked->hFunctionalVidPn, DXGK_VIDPN_INTERFACE_VERSION_V1, &vidpn);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    status = vidpn->pfnGetTopology(Asked->hFunctionalVidPn, &topology, &paths);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    status = paths->pfnGetNumPaths(topology, &count);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    *Paths = (ULONG)count;
    if (count == 0) {
        Nothing(screen);
        return STATUS_SUCCESS;
    }
    status = vidpn->pfnAcquireSourceModeSet(Asked->hFunctionalVidPn, SOURCE, &set, &modes);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    status = modes->pfnAcquirePinnedModeInfo(set, &chosen);
    if (NT_SUCCESS(status) && chosen == NULL) {
        /* Nothing is chosen, so nothing is shown. */
        Nothing(screen);
        status = STATUS_SUCCESS;
    } else if (NT_SUCCESS(status)) {
        const D3DKMDT_GRAPHICS_RENDERING_FORMAT *format = &chosen->Format.Graphics;

        if (chosen->Type != D3DKMDT_RMT_GRAPHICS || format->PixelFormat != D3DDDIFMT_A8R8G8B8 ||
            format->PrimSurfSize.cx == 0 || format->PrimSurfSize.cx > screen->About.Width ||
            format->PrimSurfSize.cy == 0 || format->PrimSurfSize.cy > screen->About.Height) {
            status = STATUS_GRAPHICS_INVALID_VIDEO_PRESENT_SOURCE_MODE;
        } else {
            screen->Width = format->PrimSurfSize.cx;
            screen->Height = format->PrimSurfSize.cy;
            (VOID)DswAskScreen(ASK_MODE, screen->Width, screen->Height, NULL);
        }
    }
    if (chosen != NULL) {
        (VOID)modes->pfnReleaseModeInfo(set, chosen);
    }
    (VOID)vidpn->pfnReleaseSourceModeSet(Asked->hFunctionalVidPn, set);
    return NT_SUCCESS(status) ? STATUS_SUCCESS : status;
}

NTSTATUS
APIENTRY
ScreenCommit(IN_CONST_HANDLE Adapter, IN_CONST_PDXGKARG_COMMITVIDPN_CONST Asked)
{
    ULONG paths;
    NTSTATUS status = Chosen(Adapter, Asked, &paths);

    return ToldOf(STEP_CHOSEN, paths, status);
}

NTSTATUS
APIENTRY
ScreenPath(IN_CONST_HANDLE Adapter, IN_CONST_PDXGKARG_UPDATEACTIVEVIDPNPRESENTPATH_CONST Asked)
{
    UNREFERENCED_PARAMETER(Adapter);
    UNREFERENCED_PARAMETER(Asked);
    return Told(STEP_PATH, STATUS_SUCCESS);
}

NTSTATUS
APIENTRY
ScreenMonitorModes(IN_CONST_HANDLE Adapter, IN_CONST_PDXGKARG_RECOMMENDMONITORMODES_CONST Asked)
{
    PSCREEN screen = Adapter;
    const DXGK_MONITORSOURCEMODESET_INTERFACE *modes = Asked->pMonitorSourceModeSetInterface;
    D3DKMDT_MONITOR_SOURCE_MODE *mode = NULL;
    NTSTATUS status;

    status = modes->pfnCreateNewModeInfo(Asked->hMonitorSourceModeSet, &mode);
    if (!NT_SUCCESS(status)) {
        return Told(STEP_MONITOR, status);
    }
    SignalOf(screen, &mode->VideoSignalInfo);
    mode->ColorBasis = D3DKMDT_CB_SRGB;
    mode->ColorCoeffDynamicRanges.FirstChannel = 8;
    mode->ColorCoeffDynamicRanges.SecondChannel = 8;
    mode->ColorCoeffDynamicRanges.ThirdChannel = 8;
    mode->ColorCoeffDynamicRanges.FourthChannel = 8;
    mode->Origin = D3DKMDT_MCO_DRIVER;
    mode->Preference = D3DKMDT_MP_PREFERRED;
    status = modes->pfnAddMode(Asked->hMonitorSourceModeSet, mode);
    if (!NT_SUCCESS(status)) {
        (VOID)modes->pfnReleaseModeInfo(Asked->hMonitorSourceModeSet, mode);
    }
    (VOID)Told(STEP_MONITOR, status);
    /* Windows may know the same one already. */
    return NT_SUCCESS(status) || status == STATUS_GRAPHICS_MODE_ALREADY_IN_MODESET ? STATUS_SUCCESS : status;
}

NTSTATUS
APIENTRY
ScreenHardware(IN_CONST_HANDLE Adapter, INOUT_PDXGKARG_QUERYVIDPNHWCAPABILITY Asked)
{
    UNREFERENCED_PARAMETER(Adapter);
    /* Windows turns, stretches and doubles the picture itself. */
    RtlZeroMemory(&Asked->VidPnHWCaps, sizeof(Asked->VidPnHWCaps));
    return STATUS_SUCCESS;
}

/* A part of the picture, as far as it is in the picture. Whether anything of it is. */
static BOOLEAN
Inside(_In_ const SCREEN *Screen, _In_ const RECT *Part, _Out_ RECT *Into)
{
    Into->left = max(Part->left, 0);
    Into->top = max(Part->top, 0);
    Into->right = min(Part->right, (LONG)Screen->Width);
    Into->bottom = min(Part->bottom, (LONG)Screen->Height);
    return Into->left < Into->right && Into->top < Into->bottom;
}

/* Tells the process of the new parts of the picture. */
static NTSTATUS
Present(_In_ const SCREEN *screen, _In_ const DXGKARG_PRESENT_DISPLAYONLY *Asked)
{
    ULONG count = Asked->NumMoves + Asked->NumDirtyRects;
    LONG top = MAXLONG;
    LONG bottom = 0;
    NEW_PARTS parts;
    ULONG index;
    PUCHAR first;
    PMDL pages;
    NTSTATUS status = STATUS_SUCCESS;

    if (Asked->VidPnSourceId != SOURCE || Asked->BytesPerPixel != BYTES || Asked->Pitch <= 0) {
        return STATUS_INVALID_PARAMETER;
    }
    if (screen->Width == 0) {
        return STATUS_SUCCESS;
    }
    /* What was only moved is in the picture at its new place as well, so that is a new part like any other. */
#define PART(at) ((at) < Asked->NumMoves ? &Asked->pMoves[at].DestRect : &Asked->pDirtyRect[(at) - Asked->NumMoves])
    for (index = 0; index < count; index++) {
        RECT part;

        if (Inside(screen, PART(index), &part)) {
            top = min(top, part.top);
            bottom = max(bottom, part.bottom);
        }
    }
    if (top >= bottom) {
        return STATUS_SUCCESS;
    }

    /* The picture is a program's memory, which may be away. It stays there while the process reads it. */
    first = (PUCHAR)Asked->pSource + (SIZE_T)Asked->Pitch * (ULONG)top;
    pages = IoAllocateMdl(first, (ULONG)Asked->Pitch * (ULONG)(bottom - top), FALSE, FALSE, NULL);
    if (pages == NULL) {
        return STATUS_INSUFFICIENT_RESOURCES;
    }
    __try {
        MmProbeAndLockPages(pages, KernelMode, IoReadAccess);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        status = GetExceptionCode();
    }
    if (!NT_SUCCESS(status)) {
        IoFreeMdl(pages);
        return status;
    }
    RtlZeroMemory(&parts, sizeof(parts));
    parts.Picture = (ULONG64)(ULONG_PTR)Asked->pSource;
    parts.Pitch = (ULONG)Asked->Pitch;
    for (index = 0; index < count; index++) {
        if (Inside(screen, PART(index), &parts.Parts[parts.Count])) {
            parts.Count++;
        }
        /* The last ones say that the picture is whole with them. */
        if (parts.Count == PARTS || index + 1 == count) {
            (VOID)DswAskScreen(ASK_PARTS, index + 1 == count, sizeof(parts), &parts);
            parts.Count = 0;
        }
    }
#undef PART
    MmUnlockPages(pages);
    IoFreeMdl(pages);
    return STATUS_SUCCESS;
}

NTSTATUS
APIENTRY
ScreenPresent(IN_CONST_HANDLE Adapter, IN_CONST_PDXGKARG_PRESENT_DISPLAYONLY Asked)
{
    PSCREEN screen = Adapter;
    NTSTATUS status = Present(screen, Asked);

    /* The first one, and each that could not be shown. */
    if (!screen->HasPicture || !NT_SUCCESS(status)) {
        screen->HasPicture = TRUE;
        (VOID)ToldOf(STEP_PRESENTED, screen->Width, status);
    }
    return status;
}

NTSTATUS
ScreenStopAndRelease(_In_ PVOID Context, _In_ D3DDDI_VIDEO_PRESENT_TARGET_ID Target, _Out_ PDXGK_DISPLAY_INFORMATION Info)
{
    UNREFERENCED_PARAMETER(Target);
    /* There is no memory of the display that another driver could go on with. */
    RtlZeroMemory(Info, sizeof(*Info));
    Nothing(Context);
    return STATUS_SUCCESS;
}

NTSTATUS
ScreenOfSystem(
    _In_ PVOID Context,
    _In_ D3DDDI_VIDEO_PRESENT_TARGET_ID Target,
    _In_ PDXGKARG_SYSTEM_DISPLAY_ENABLE_FLAGS Flags,
    _Out_ UINT *Width,
    _Out_ UINT *Height,
    _Out_ D3DDDIFORMAT *Format)
{
    UNREFERENCED_PARAMETER(Context);
    UNREFERENCED_PARAMETER(Target);
    UNREFERENCED_PARAMETER(Flags);
    /* The process that runs the kernel says itself what stopped it. */
    *Width = 0;
    *Height = 0;
    *Format = D3DDDIFMT_UNKNOWN;
    return STATUS_NOT_SUPPORTED;
}

VOID
ScreenOfSystemWrite(
    _In_ PVOID Context,
    _In_reads_bytes_(Height * Stride) PVOID Picture,
    _In_ UINT Width,
    _In_ UINT Height,
    _In_ UINT Stride,
    _In_ UINT Left,
    _In_ UINT Top)
{
    UNREFERENCED_PARAMETER(Context);
    UNREFERENCED_PARAMETER(Picture);
    UNREFERENCED_PARAMETER(Width);
    UNREFERENCED_PARAMETER(Height);
    UNREFERENCED_PARAMETER(Stride);
    UNREFERENCED_PARAMETER(Left);
    UNREFERENCED_PARAMETER(Top);
}

/* What Windows' part of the driver does for a new device. */
static PDRIVER_ADD_DEVICE SystemAdd;

DRIVER_ADD_DEVICE ScreenTake;

/* The same, and what came of it is told. */
NTSTATUS
ScreenTake(_In_ PDRIVER_OBJECT Driver, _In_ PDEVICE_OBJECT Device)
{
    return Told(STEP_TAKEN, SystemAdd(Driver, Device));
}

NTSTATUS
DriverEntry(_In_ PDRIVER_OBJECT Driver, _In_ PUNICODE_STRING Settings)
{
    KMDDOD_INITIALIZATION_DATA data;
    INTEGRITY integrity = {sizeof(integrity), 0};
    NTSTATUS status;

    (VOID)Told(STEP_BEGAN, STATUS_SUCCESS);
    if (NT_SUCCESS(ZwQuerySystemInformation(CODE_INTEGRITY, &integrity, sizeof(integrity), NULL))) {
        (VOID)Told(STEP_CHECKED, (NTSTATUS)integrity.Options);
    }
    RtlZeroMemory(&data, sizeof(data));
    data.Version = DXGKDDI_INTERFACE_VERSION;
    data.DxgkDdiAddDevice = ScreenAdd;
    data.DxgkDdiStartDevice = ScreenStart;
    data.DxgkDdiStopDevice = ScreenStop;
    data.DxgkDdiRemoveDevice = ScreenRemove;
    data.DxgkDdiResetDevice = ScreenReset;
    data.DxgkDdiDispatchIoRequest = ScreenIo;
    data.DxgkDdiInterruptRoutine = ScreenInterrupt;
    data.DxgkDdiDpcRoutine = ScreenDpc;
    data.DxgkDdiQueryChildRelations = ScreenChildren;
    data.DxgkDdiQueryChildStatus = ScreenChildStatus;
    data.DxgkDdiQueryDeviceDescriptor = ScreenDescriptor;
    data.DxgkDdiSetPowerState = ScreenPower;
    data.DxgkDdiUnload = ScreenUnload;
    data.DxgkDdiQueryAdapterInfo = ScreenAbout;
    data.DxgkDdiSetPointerPosition = ScreenPointer;
    data.DxgkDdiSetPointerShape = ScreenPointerShape;
    data.DxgkDdiIsSupportedVidPn = ScreenIsSupported;
    data.DxgkDdiRecommendFunctionalVidPn = ScreenRecommend;
    data.DxgkDdiEnumVidPnCofuncModality = ScreenModes;
    data.DxgkDdiSetVidPnSourceVisibility = ScreenVisible;
    data.DxgkDdiCommitVidPn = ScreenCommit;
    data.DxgkDdiUpdateActiveVidPnPresentPath = ScreenPath;
    data.DxgkDdiRecommendMonitorModes = ScreenMonitorModes;
    data.DxgkDdiQueryVidPnHWCapability = ScreenHardware;
    data.DxgkDdiPresentDisplayOnly = ScreenPresent;
    data.DxgkDdiStopDeviceAndReleasePostDisplayOwnership = ScreenStopAndRelease;
    data.DxgkDdiSystemDisplayEnable = ScreenOfSystem;
    data.DxgkDdiSystemDisplayWrite = ScreenOfSystemWrite;
    status = Told(STEP_KNOWN, DxgkInitializeDisplayOnlyDriver(Driver, Settings, &data));
    /* Windows' part of the driver takes a device before it asks this one to, and may refuse it without a word. */
    if (NT_SUCCESS(status) && Driver->DriverExtension->AddDevice != NULL) {
        SystemAdd = Driver->DriverExtension->AddDevice;
        Driver->DriverExtension->AddDevice = ScreenTake;
    }
    return status;
}
