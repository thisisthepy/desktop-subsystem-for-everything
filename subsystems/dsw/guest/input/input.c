/* The guest's keyboard and mouse: a HID minidriver whose device is what the user of the host does.
 *
 * Windows' own class driver for such devices (HidClass) asks this one for the next report and waits. What the user did
 * waits in the process that runs the kernel. The first that waits comes as an interrupt, which the tables of devices give
 * this device, and then all of it is got by one instruction. Nobody asks while there is nothing, and nothing is timed.
 *
 * The device has a second interrupt, which is not about the input: the process has a message for a program, and the disk's
 * driver, which carries these, has no device that Windows would give an interrupt. It is told by a callback of the kernel's.
 */

#include <ntddk.h>
#include <hidport.h>

/* What the process is asked for. The numbers are those of kernel/nt/src/input.rs. */
#define ASK_READY 0
#define ASK_NEXT 1
#define ASK_STEP 2
#define ASK_SAID 3

/* How far the driver came, which ASK_STEP tells with a number. */
#define STEP_BEGAN 0
#define STEP_ADDED 1
#define STEP_GIVEN 2
#define STEP_HEARS 3
#define STEP_DESCRIBED 4
#define STEP_WAITS 5
#define STEP_HEARD 6
#define STEP_MESSAGES 7

/* What it is asked with. The answer is 0, or for ASK_NEXT how many came. More than there is room for is none: that is what
 * a port says that nobody is at. */
ULONG DswAskInput(ULONG64 What, ULONG64 One, ULONG64 Other, PVOID Memory);

/* How many reports are got at once, and the longest one. */
#define REPORTS 32
#define LONGEST 31

typedef struct _REPORT {
    UCHAR Length;
    UCHAR Bytes[LONGEST];
} REPORT;
C_ASSERT(sizeof(REPORT) == 32);

/* The numbers of the reports that Windows says something to as well. */
#define REPORT_KEYBOARD 1
#define REPORT_MOUSE 2
#define REPORT_MOVES 4
#define REPORT_FINGERS 5

/* How many fingers there may be at once. That of kernel/nt/src/input.rs is the same. */
#define FINGERS 0x0A

/* The two wheels of a mouse. Each turns by whole notches, until Windows says that it takes parts of them (a resolution
 * multiplier): a notch is 120 then, as it is in every message of a wheel. */
#define WHEELS \
    0xA1, 0x02, 0x09, 0x48, 0x15, 0x00, 0x25, 0x01, 0x35, 0x01, 0x45, 0x78, 0x75, 0x02, 0x95, 0x01, 0xB1, 0x02, \
    0x35, 0x00, 0x45, 0x00, 0x09, 0x38, 0x16, 0x01, 0x80, 0x26, 0xFF, 0x7F, 0x75, 0x10, 0x81, 0x06, 0xC0, \
    0xA1, 0x02, 0x09, 0x48, 0x15, 0x00, 0x25, 0x01, 0x35, 0x01, 0x45, 0x78, 0x75, 0x02, 0x95, 0x01, 0xB1, 0x02, \
    0x35, 0x00, 0x45, 0x00, 0x75, 0x04, 0xB1, 0x03, 0x05, 0x0C, 0x0A, 0x38, 0x02, 0x16, 0x01, 0x80, 0x26, 0xFF, 0x7F, \
    0x75, 0x10, 0x81, 0x06, 0xC0

/* Where something is on the screen, and how large that is: 1280 by 800 points, of which 96 are an inch. */
#define PLACE \
    0x05, 0x01, 0x15, 0x00, 0x26, 0xFF, 0x7F, 0x75, 0x10, 0x95, 0x01, 0x55, 0x0E, 0x65, 0x13, 0x35, 0x00, \
    0x46, 0x35, 0x05, 0x09, 0x30, 0x81, 0x02, 0x46, 0x41, 0x03, 0x09, 0x31, 0x81, 0x02, \
    0x45, 0x00, 0x55, 0x00, 0x65, 0x00

/* A finger: whether it touches, and whether it means to, its number, and where it is. */
#define FINGER \
    0x05, 0x0D, 0x09, 0x22, 0xA1, 0x02, 0x09, 0x42, 0x09, 0x47, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x02, \
    0x81, 0x02, 0x95, 0x06, 0x81, 0x03, 0x09, 0x51, 0x25, FINGERS, 0x75, 0x08, 0x95, 0x01, 0x81, 0x02, PLACE, 0xC0

/* The keys, buttons and wheels that there are. The reports of kernel/nt/src/input.rs have this form. */
static const UCHAR Descriptor[] = {
    /* A keyboard: the eight keys that go with others, and a bit for each of the rest. */
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x85, 0x01,
    0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02,
    0x19, 0x04, 0x29, 0xDF, 0x96, 0xDC, 0x00, 0x81, 0x02,
    0x95, 0x04, 0x81, 0x03,
    /* Its lights, which say which locks are on. */
    0x05, 0x08, 0x19, 0x01, 0x29, 0x03, 0x95, 0x03, 0x91, 0x02, 0x95, 0x05, 0x91, 0x03,
    0xC0,
    /* A mouse: five buttons, where it is on the screen, and its two wheels. */
    0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xA1, 0x00,
    0x05, 0x09, 0x19, 0x01, 0x29, 0x05, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x05, 0x81, 0x02,
    0x75, 0x03, 0x95, 0x01, 0x81, 0x03,
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26, 0xFF, 0x7F, 0x75, 0x10, 0x95, 0x02, 0x81, 0x02,
    WHEELS,
    0xC0, 0xC0,
    /* The keys of a player and of a browser: the one that is down. */
    0x05, 0x0C, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x03,
    0x19, 0x00, 0x2A, 0xFF, 0x03, 0x15, 0x00, 0x26, 0xFF, 0x03, 0x75, 0x10, 0x95, 0x01, 0x81, 0x00,
    0xC0,
    /* A mouse that says how far it moved, for a program that holds the pointer. */
    0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x85, 0x04, 0x09, 0x01, 0xA1, 0x00,
    0x05, 0x09, 0x19, 0x01, 0x29, 0x05, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x05, 0x81, 0x02,
    0x75, 0x03, 0x95, 0x01, 0x81, 0x03,
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x16, 0x01, 0x80, 0x26, 0xFF, 0x7F, 0x75, 0x10, 0x95, 0x02, 0x81, 0x06,
    WHEELS,
    0xC0, 0xC0,
    /* A screen that is touched: four fingers in a report, the time in tenths of a millisecond, and how many fingers there
     * are in all, which is told once when they need more reports. And how many there may be. */
    0x05, 0x0D, 0x09, 0x04, 0xA1, 0x01, 0x85, 0x05,
    FINGER, FINGER, FINGER, FINGER,
    0x05, 0x0D, 0x09, 0x56, 0x15, 0x00, 0x27, 0xFF, 0xFF, 0x00, 0x00, 0x75, 0x10, 0x95, 0x01,
    0x55, 0x0C, 0x66, 0x01, 0x10, 0x35, 0x00, 0x47, 0xFF, 0xFF, 0x00, 0x00, 0x81, 0x02,
    0x45, 0x00, 0x55, 0x00, 0x65, 0x00,
    0x09, 0x54, 0x25, FINGERS, 0x75, 0x08, 0x81, 0x02,
    0x09, 0x55, 0xB1, 0x02,
    0xC0,
    /* A pen: whether its tip touches, its first button, whether its other end does and is the one that is near, whether it is
     * near at all, and its second button. Then where it is, how hard it is pressed, and how it leans in hundredths of a
     * degree. */
    0x05, 0x0D, 0x09, 0x02, 0xA1, 0x01, 0x85, 0x06, 0x09, 0x20, 0xA1, 0x00,
    0x09, 0x42, 0x09, 0x44, 0x09, 0x45, 0x09, 0x3C, 0x09, 0x32, 0x09, 0x5A,
    0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x06, 0x81, 0x02, 0x95, 0x02, 0x81, 0x03,
    PLACE,
    0x05, 0x0D, 0x09, 0x30, 0x26, 0xFF, 0x0F, 0x81, 0x02,
    0x09, 0x3D, 0x09, 0x3E, 0x16, 0xD8, 0xDC, 0x26, 0x28, 0x23, 0x35, 0xA6, 0x45, 0x5A, 0x65, 0x14, 0x95, 0x02, 0x81, 0x02,
    0x35, 0x00, 0x45, 0x00, 0x65, 0x00,
    0xC0, 0xC0};

typedef struct _INPUT {
    /* The requests for a report that wait, and what guards their list. */
    IO_CSQ Queue;
    LIST_ENTRY Waiting;
    KSPIN_LOCK QueueLock;
    /* The reports that were got and not handed on yet, from `At` on, and what guards all below. */
    KSPIN_LOCK Lock;
    REPORT Reports[REPORTS];
    ULONG At;
    ULONG Count;
    /* The process has more, as far as is known here. */
    BOOLEAN HasMore;
    /* Somebody hands reports on, and looks again before he ends. */
    BOOLEAN IsBusy;
    /* Of what is told once. */
    BOOLEAN Waited;
    BOOLEAN Heard;
    /* What Windows said last of the wheels of each mouse. */
    UCHAR Wheels;
    UCHAR WheelsOfMoves;
    /* The one of the input, and the one of the messages. */
    PKINTERRUPT Interrupts[2];
    KDPC Dpc;
    KDPC MessageDpc;
    PCALLBACK_OBJECT Message;
} INPUT, *PINPUT;

DRIVER_INITIALIZE DriverEntry;
DRIVER_ADD_DEVICE InputAdd;
DRIVER_UNLOAD InputUnload;
_Dispatch_type_(IRP_MJ_PNP) DRIVER_DISPATCH InputPnp;
_Dispatch_type_(IRP_MJ_POWER) DRIVER_DISPATCH InputPower;
_Dispatch_type_(IRP_MJ_SYSTEM_CONTROL) DRIVER_DISPATCH InputPass;
_Dispatch_type_(IRP_MJ_INTERNAL_DEVICE_CONTROL) DRIVER_DISPATCH InputControl;
IO_COMPLETION_ROUTINE InputStarted;
KSERVICE_ROUTINE InputInterrupt;
KDEFERRED_ROUTINE InputDpc;
KSERVICE_ROUTINE MessageInterrupt;
KDEFERRED_ROUTINE MessageDpc;
IO_CSQ_INSERT_IRP QueueInsert;
IO_CSQ_REMOVE_IRP QueueRemove;
IO_CSQ_PEEK_NEXT_IRP QueuePeek;
IO_CSQ_ACQUIRE_LOCK QueueAcquire;
IO_CSQ_RELEASE_LOCK QueueRelease;
IO_CSQ_COMPLETE_CANCELED_IRP QueueCancel;

#define EXTENSION(device) ((PHID_DEVICE_EXTENSION)(device)->DeviceExtension)
#define INPUT_OF(device) ((PINPUT)EXTENSION(device)->MiniDeviceExtension)

static VOID
Told(_In_ ULONG Step, _In_ ULONG Number)
{
    (VOID)DswAskInput(ASK_STEP, Step, Number, NULL);
}

/* The list of requests, in the form that Windows has for one whose parts may be taken back at any time. */

VOID
QueueInsert(_In_ PIO_CSQ Queue, _In_ PIRP Irp)
{
    InsertTailList(&CONTAINING_RECORD(Queue, INPUT, Queue)->Waiting, &Irp->Tail.Overlay.ListEntry);
}

VOID
QueueRemove(_In_ PIO_CSQ Queue, _In_ PIRP Irp)
{
    UNREFERENCED_PARAMETER(Queue);
    RemoveEntryList(&Irp->Tail.Overlay.ListEntry);
}

PIRP
QueuePeek(_In_ PIO_CSQ Queue, _In_ PIRP Irp, _In_ PVOID Context)
{
    PLIST_ENTRY head = &CONTAINING_RECORD(Queue, INPUT, Queue)->Waiting;
    PLIST_ENTRY next = Irp == NULL ? head->Flink : Irp->Tail.Overlay.ListEntry.Flink;

    UNREFERENCED_PARAMETER(Context);
    return next == head ? NULL : CONTAINING_RECORD(next, IRP, Tail.Overlay.ListEntry);
}

_IRQL_raises_(DISPATCH_LEVEL)
_Acquires_lock_(CONTAINING_RECORD(Queue, INPUT, Queue)->QueueLock)
VOID
QueueAcquire(_In_ PIO_CSQ Queue, _Out_ PKIRQL Irql)
{
    KeAcquireSpinLock(&CONTAINING_RECORD(Queue, INPUT, Queue)->QueueLock, Irql);
}

_IRQL_requires_(DISPATCH_LEVEL)
_Releases_lock_(CONTAINING_RECORD(Queue, INPUT, Queue)->QueueLock)
VOID
QueueRelease(_In_ PIO_CSQ Queue, _In_ KIRQL Irql)
{
    KeReleaseSpinLock(&CONTAINING_RECORD(Queue, INPUT, Queue)->QueueLock, Irql);
}

static NTSTATUS
Complete(_In_ PIRP Irp, _In_ NTSTATUS Status, _In_ ULONG_PTR Length)
{
    Irp->IoStatus.Status = Status;
    Irp->IoStatus.Information = Length;
    IoCompleteRequest(Irp, NT_SUCCESS(Status) ? IO_KEYBOARD_INCREMENT : IO_NO_INCREMENT);
    return Status;
}

VOID
QueueCancel(_In_ PIO_CSQ Queue, _In_ PIRP Irp)
{
    UNREFERENCED_PARAMETER(Queue);
    (VOID)Complete(Irp, STATUS_CANCELLED, 0);
}

/* Hands on as many reports as there are requests for, and gets more of them while there are some. A request that is done
 * brings the next one before it comes back, and that one ends here too: it only leaves its request, so that the reports go
 * on in their order and not one inside the other. */
static VOID
HandOn(_Inout_ PINPUT Input)
{
    KIRQL irql;

    KeAcquireSpinLock(&Input->Lock, &irql);
    if (Input->IsBusy) {
        KeReleaseSpinLock(&Input->Lock, irql);
        return;
    }
    Input->IsBusy = TRUE;
    for (;;) {
        const REPORT *report;
        ULONG length;
        ULONG room;
        PIRP irp;

        if (Input->Count == 0 && Input->HasMore) {
            ULONG count = DswAskInput(ASK_NEXT, REPORTS, sizeof(Input->Reports), Input->Reports);

            Input->At = 0;
            Input->Count = count <= REPORTS ? count : 0;
            Input->HasMore = count == REPORTS;
        }
        if (Input->Count == 0) {
            break;
        }
        irp = IoCsqRemoveNextIrp(&Input->Queue, NULL);
        if (irp == NULL) {
            break;
        }
        report = &Input->Reports[Input->At];
        length = min(report->Length, LONGEST);
        room = IoGetCurrentIrpStackLocation(irp)->Parameters.DeviceIoControl.OutputBufferLength;
        if (length <= room) {
            RtlCopyMemory(irp->UserBuffer, report->Bytes, length);
        }
        Input->At++;
        Input->Count--;
        KeReleaseSpinLock(&Input->Lock, irql);
        (VOID)Complete(irp, length <= room ? STATUS_SUCCESS : STATUS_INVALID_BUFFER_SIZE, length <= room ? length : 0);
        KeAcquireSpinLock(&Input->Lock, &irql);
    }
    Input->IsBusy = FALSE;
    KeReleaseSpinLock(&Input->Lock, irql);
}

/* The process has something. Its interrupt comes once and is for nobody else, so there is nothing to ask or to end. */
BOOLEAN
InputInterrupt(_In_ PKINTERRUPT Interrupt, _In_opt_ PVOID Context)
{
    PINPUT input = Context;

    UNREFERENCED_PARAMETER(Interrupt);
    if (input != NULL) {
        (VOID)KeInsertQueueDpc(&input->Dpc, NULL, NULL);
    }
    return TRUE;
}

VOID
InputDpc(_In_ PKDPC Dpc, _In_opt_ PVOID Context, _In_opt_ PVOID One, _In_opt_ PVOID Other)
{
    PINPUT input = Context;

    UNREFERENCED_PARAMETER(Dpc);
    UNREFERENCED_PARAMETER(One);
    UNREFERENCED_PARAMETER(Other);
    if (input == NULL) {
        return;
    }
    if (!input->Heard) {
        input->Heard = TRUE;
        Told(STEP_HEARD, 0);
    }
    KeAcquireSpinLockAtDpcLevel(&input->Lock);
    input->HasMore = TRUE;
    KeReleaseSpinLockFromDpcLevel(&input->Lock);
    HandOn(input);
}

/* The process has a message for a program, or room for one. */
BOOLEAN
MessageInterrupt(_In_ PKINTERRUPT Interrupt, _In_opt_ PVOID Context)
{
    PINPUT input = Context;

    UNREFERENCED_PARAMETER(Interrupt);
    if (input != NULL) {
        (VOID)KeInsertQueueDpc(&input->MessageDpc, NULL, NULL);
    }
    return TRUE;
}

VOID
MessageDpc(_In_ PKDPC Dpc, _In_opt_ PVOID Context, _In_opt_ PVOID One, _In_opt_ PVOID Other)
{
    PINPUT input = Context;

    UNREFERENCED_PARAMETER(Dpc);
    UNREFERENCED_PARAMETER(One);
    UNREFERENCED_PARAMETER(Other);
    if (input != NULL && input->Message != NULL) {
        ExNotifyCallback(input->Message, NULL, NULL);
    }
}

NTSTATUS
InputAdd(_In_ PDRIVER_OBJECT Driver, _In_ PDEVICE_OBJECT Device)
{
    UNICODE_STRING name = RTL_CONSTANT_STRING(L"\\Callback\\DswLink");
    PINPUT input = INPUT_OF(Device);
    OBJECT_ATTRIBUTES attributes;
    NTSTATUS status;

    UNREFERENCED_PARAMETER(Driver);
    /* The device is the class driver's own here, and this one has a part of it. */
    RtlZeroMemory(input, sizeof(*input));
    InitializeListHead(&input->Waiting);
    KeInitializeSpinLock(&input->QueueLock);
    KeInitializeSpinLock(&input->Lock);
    KeInitializeDpc(&input->Dpc, InputDpc, input);
    KeInitializeDpc(&input->MessageDpc, MessageDpc, input);
    /* Whichever driver comes first makes it. Without it there is an input all the same. */
    InitializeObjectAttributes(&attributes, &name, OBJ_CASE_INSENSITIVE | OBJ_PERMANENT, NULL, NULL);
    if (!NT_SUCCESS(ExCreateCallback(&input->Message, &attributes, TRUE, TRUE))) {
        input->Message = NULL;
    }
    status = IoCsqInitialize(
        &input->Queue, QueueInsert, QueueRemove, QueuePeek, QueueAcquire, QueueRelease, QueueCancel);
    Device->Flags &= ~DO_DEVICE_INITIALIZING;
    Told(STEP_ADDED, (ULONG)status);
    return status;
}

NTSTATUS
InputStarted(_In_ PDEVICE_OBJECT Device, _In_ PIRP Irp, _In_reads_opt_(_Inexpressible_("varies")) PVOID Context)
{
    UNREFERENCED_PARAMETER(Device);
    UNREFERENCED_PARAMETER(Irp);
    if (Context != NULL) {
        (VOID)KeSetEvent(Context, IO_NO_INCREMENT, FALSE);
    }
    /* Whoever waits goes on with it. */
    return STATUS_MORE_PROCESSING_REQUIRED;
}

/* Has one interrupt that Windows gave the device come to `Routine`. A device with more than one says which it means. */
static NTSTATUS
Connect(
    _In_ PDEVICE_OBJECT Device,
    _In_ const CM_PARTIAL_RESOURCE_DESCRIPTOR *Given,
    _In_ PKSERVICE_ROUTINE Routine,
    _Out_ PKINTERRUPT *Interrupt)
{
    IO_CONNECT_INTERRUPT_PARAMETERS asked;

    *Interrupt = NULL;
    RtlZeroMemory(&asked, sizeof(asked));
    asked.Version = CONNECT_FULLY_SPECIFIED;
    asked.FullySpecified.PhysicalDeviceObject = EXTENSION(Device)->PhysicalDeviceObject;
    asked.FullySpecified.InterruptObject = Interrupt;
    asked.FullySpecified.ServiceRoutine = Routine;
    asked.FullySpecified.ServiceContext = INPUT_OF(Device);
    asked.FullySpecified.SynchronizeIrql = (KIRQL)Given->u.Interrupt.Level;
    asked.FullySpecified.Irql = (KIRQL)Given->u.Interrupt.Level;
    asked.FullySpecified.Vector = Given->u.Interrupt.Vector;
    asked.FullySpecified.InterruptMode =
        (Given->Flags & CM_RESOURCE_INTERRUPT_LATCHED) != 0 ? Latched : LevelSensitive;
    asked.FullySpecified.ShareVector = Given->ShareDisposition == CmResourceShareShared;
    asked.FullySpecified.ProcessorEnableMask = Given->u.Interrupt.Affinity;
    return IoConnectInterruptEx(&asked);
}

/* Has the interrupts that Windows gave the device come here, and the process know which one that of the input is. They are in
 * the order in which the tables of devices have them. */
static NTSTATUS
Hear(_In_ PDEVICE_OBJECT Device, _In_opt_ PCM_RESOURCE_LIST Resources)
{
    PINPUT input = INPUT_OF(Device);
    const CM_PARTIAL_RESOURCE_DESCRIPTOR *given[RTL_NUMBER_OF(input->Interrupts)] = {NULL, NULL};
    ULONG count = 0;
    NTSTATUS status;
    ULONG index;

    if (Resources != NULL && Resources->Count != 0) {
        const CM_PARTIAL_RESOURCE_LIST *list = &Resources->List[0].PartialResourceList;

        for (index = 0; index < list->Count && count < RTL_NUMBER_OF(given); index++) {
            if (list->PartialDescriptors[index].Type == CmResourceTypeInterrupt) {
                given[count++] = &list->PartialDescriptors[index];
            }
        }
    }
    Told(STEP_GIVEN, given[0] == NULL ? 0 : given[0]->u.Interrupt.Vector);
    if (given[0] == NULL) {
        return STATUS_DEVICE_CONFIGURATION_ERROR;
    }
    status = Connect(Device, given[0], InputInterrupt, &input->Interrupts[0]);
    Told(STEP_HEARS, (ULONG)status);
    if (!NT_SUCCESS(status)) {
        input->Interrupts[0] = NULL;
        return status;
    }
    if (DswAskInput(ASK_READY, given[0]->u.Interrupt.Vector, 0, NULL) != 0) {
        return STATUS_NO_SUCH_DEVICE;
    }
    /* Without this one the input works, and programs hear nothing of the host. */
    status = given[1] == NULL ? STATUS_DEVICE_CONFIGURATION_ERROR
                              : Connect(Device, given[1], MessageInterrupt, &input->Interrupts[1]);
    Told(STEP_MESSAGES, (ULONG)status);
    if (!NT_SUCCESS(status)) {
        input->Interrupts[1] = NULL;
    }
    return STATUS_SUCCESS;
}

/* Nothing comes from here on, and nobody waits for anything any more. */
static VOID
End(_In_ PDEVICE_OBJECT Device)
{
    PINPUT input = INPUT_OF(Device);
    BOOLEAN had = FALSE;
    ULONG index;
    PIRP irp;

    if (input->Interrupts[0] != NULL) {
        (VOID)DswAskInput(ASK_READY, 0, 0, NULL);
    }
    for (index = 0; index < RTL_NUMBER_OF(input->Interrupts); index++) {
        IO_DISCONNECT_INTERRUPT_PARAMETERS asked;

        if (input->Interrupts[index] == NULL) {
            continue;
        }
        RtlZeroMemory(&asked, sizeof(asked));
        asked.Version = CONNECT_FULLY_SPECIFIED;
        asked.ConnectionContext.InterruptObject = input->Interrupts[index];
        IoDisconnectInterruptEx(&asked);
        input->Interrupts[index] = NULL;
        had = TRUE;
    }
    if (had) {
        KeFlushQueuedDpcs();
    }
    while ((irp = IoCsqRemoveNextIrp(&input->Queue, NULL)) != NULL) {
        (VOID)Complete(irp, STATUS_CANCELLED, 0);
    }
}

NTSTATUS
InputPass(_In_ PDEVICE_OBJECT Device, _Inout_ PIRP Irp)
{
    IoSkipCurrentIrpStackLocation(Irp);
    return IoCallDriver(EXTENSION(Device)->NextDeviceObject, Irp);
}

NTSTATUS
InputPower(_In_ PDEVICE_OBJECT Device, _Inout_ PIRP Irp)
{
    IoSkipCurrentIrpStackLocation(Irp);
    return PoCallDriver(EXTENSION(Device)->NextDeviceObject, Irp);
}

NTSTATUS
InputPnp(_In_ PDEVICE_OBJECT Device, _Inout_ PIRP Irp)
{
    PIO_STACK_LOCATION stack = IoGetCurrentIrpStackLocation(Irp);
    NTSTATUS status;
    KEVENT event;

    switch (stack->MinorFunction) {
    case IRP_MN_START_DEVICE:
        /* The device is there once those below have started it. */
        KeInitializeEvent(&event, NotificationEvent, FALSE);
        IoCopyCurrentIrpStackLocationToNext(Irp);
        IoSetCompletionRoutine(Irp, InputStarted, &event, TRUE, TRUE, TRUE);
        status = IoCallDriver(EXTENSION(Device)->NextDeviceObject, Irp);
        if (status == STATUS_PENDING) {
            (VOID)KeWaitForSingleObject(&event, Executive, KernelMode, FALSE, NULL);
            status = Irp->IoStatus.Status;
        }
        if (NT_SUCCESS(status)) {
            status = Hear(Device, stack->Parameters.StartDevice.AllocatedResourcesTranslated);
            if (!NT_SUCCESS(status)) {
                End(Device);
            }
        }
        Irp->IoStatus.Status = status;
        IoCompleteRequest(Irp, IO_NO_INCREMENT);
        return status;
    case IRP_MN_STOP_DEVICE:
    case IRP_MN_SURPRISE_REMOVAL:
    case IRP_MN_REMOVE_DEVICE:
        End(Device);
        if (stack->MinorFunction == IRP_MN_REMOVE_DEVICE && INPUT_OF(Device)->Message != NULL) {
            ObDereferenceObject(INPUT_OF(Device)->Message);
            INPUT_OF(Device)->Message = NULL;
        }
        Irp->IoStatus.Status = STATUS_SUCCESS;
        break;
    default:
        break;
    }
    return InputPass(Device, Irp);
}

/* Answers a request with as much as it wants, which is to be all of it. */
static NTSTATUS
Answer(_In_ PIRP Irp, _In_reads_bytes_(Length) const VOID *Bytes, _In_ ULONG Length)
{
    ULONG room = IoGetCurrentIrpStackLocation(Irp)->Parameters.DeviceIoControl.OutputBufferLength;

    if (Irp->UserBuffer == NULL || room < Length) {
        return Complete(Irp, STATUS_BUFFER_TOO_SMALL, 0);
    }
    RtlCopyMemory(Irp->UserBuffer, Bytes, Length);
    return Complete(Irp, STATUS_SUCCESS, Length);
}

/* Windows says something to the report that has a number: which lights are on, or how the wheels are to turn. The process
 * hears it, and what Windows may ask for is kept. */
static NTSTATUS
Said(_Inout_ PINPUT Input, _In_ PIRP Irp)
{
    const HID_XFER_PACKET *packet = Irp->UserBuffer;

    if (packet == NULL || packet->reportBuffer == NULL || packet->reportBufferLen < 2) {
        return Complete(Irp, STATUS_INVALID_PARAMETER, 0);
    }
    switch (packet->reportId) {
    case REPORT_KEYBOARD:
        break;
    case REPORT_MOUSE:
        Input->Wheels = packet->reportBuffer[1];
        break;
    case REPORT_MOVES:
        Input->WheelsOfMoves = packet->reportBuffer[1];
        break;
    default:
        return Complete(Irp, STATUS_INVALID_PARAMETER, 0);
    }
    (VOID)DswAskInput(ASK_SAID, packet->reportId, packet->reportBuffer[1], NULL);
    return Complete(Irp, STATUS_SUCCESS, packet->reportBufferLen);
}

/* Windows asks for what is said beside the reports. */
static NTSTATUS
Feature(_In_ const INPUT *Input, _In_ PIRP Irp)
{
    const HID_XFER_PACKET *packet = Irp->UserBuffer;
    UCHAR value;

    if (packet == NULL || packet->reportBuffer == NULL || packet->reportBufferLen < 2) {
        return Complete(Irp, STATUS_INVALID_PARAMETER, 0);
    }
    switch (packet->reportId) {
    case REPORT_MOUSE:
        value = Input->Wheels;
        break;
    case REPORT_MOVES:
        value = Input->WheelsOfMoves;
        break;
    case REPORT_FINGERS:
        value = FINGERS;
        break;
    default:
        return Complete(Irp, STATUS_INVALID_PARAMETER, 0);
    }
    packet->reportBuffer[0] = packet->reportId;
    packet->reportBuffer[1] = value;
    return Complete(Irp, STATUS_SUCCESS, 2);
}

NTSTATUS
InputControl(_In_ PDEVICE_OBJECT Device, _Inout_ PIRP Irp)
{
    PINPUT input = INPUT_OF(Device);
    HID_DEVICE_ATTRIBUTES attributes;
    HID_DESCRIPTOR hid;

    switch (IoGetCurrentIrpStackLocation(Irp)->Parameters.DeviceIoControl.IoControlCode) {
    case IOCTL_HID_GET_DEVICE_DESCRIPTOR:
        RtlZeroMemory(&hid, sizeof(hid));
        hid.bLength = sizeof(hid);
        hid.bDescriptorType = HID_HID_DESCRIPTOR_TYPE;
        hid.bcdHID = 0x0111;
        hid.bNumDescriptors = 1;
        hid.DescriptorList[0].bReportType = HID_REPORT_DESCRIPTOR_TYPE;
        hid.DescriptorList[0].wReportLength = sizeof(Descriptor);
        return Answer(Irp, &hid, sizeof(hid));
    case IOCTL_HID_GET_REPORT_DESCRIPTOR:
        Told(STEP_DESCRIBED, sizeof(Descriptor));
        return Answer(Irp, Descriptor, sizeof(Descriptor));
    case IOCTL_HID_GET_DEVICE_ATTRIBUTES:
        /* Makers of devices have numbers from the people of USB, and this is no such device: its maker is none. */
        RtlZeroMemory(&attributes, sizeof(attributes));
        attributes.Size = sizeof(attributes);
        attributes.VendorID = 0xFFFF;
        attributes.ProductID = 1;
        attributes.VersionNumber = 1;
        return Answer(Irp, &attributes, sizeof(attributes));
    case IOCTL_HID_READ_REPORT:
        if (Irp->UserBuffer == NULL) {
            return Complete(Irp, STATUS_INVALID_PARAMETER, 0);
        }
        if (!input->Waited) {
            input->Waited = TRUE;
            Told(STEP_WAITS, IoGetCurrentIrpStackLocation(Irp)->Parameters.DeviceIoControl.OutputBufferLength);
        }
        /* It waits, unless there is something already. */
        IoCsqInsertIrp(&input->Queue, Irp, NULL);
        HandOn(input);
        return STATUS_PENDING;
    case IOCTL_HID_SET_FEATURE:
    case IOCTL_HID_WRITE_REPORT:
    case IOCTL_HID_SET_OUTPUT_REPORT:
        return Said(input, Irp);
    case IOCTL_HID_GET_FEATURE:
        return Feature(input, Irp);
    case IOCTL_HID_ACTIVATE_DEVICE:
    case IOCTL_HID_DEACTIVATE_DEVICE:
        return Complete(Irp, STATUS_SUCCESS, 0);
    default:
        return Complete(Irp, STATUS_NOT_SUPPORTED, 0);
    }
}

VOID
InputUnload(_In_ PDRIVER_OBJECT Driver)
{
    UNREFERENCED_PARAMETER(Driver);
}

NTSTATUS
DriverEntry(_In_ PDRIVER_OBJECT Driver, _In_ PUNICODE_STRING Settings)
{
    HID_MINIDRIVER_REGISTRATION registration;
    NTSTATUS status;

    Driver->MajorFunction[IRP_MJ_PNP] = InputPnp;
    Driver->MajorFunction[IRP_MJ_POWER] = InputPower;
    Driver->MajorFunction[IRP_MJ_SYSTEM_CONTROL] = InputPass;
    Driver->MajorFunction[IRP_MJ_INTERNAL_DEVICE_CONTROL] = InputControl;
    Driver->DriverExtension->AddDevice = InputAdd;
    Driver->DriverUnload = InputUnload;

    RtlZeroMemory(&registration, sizeof(registration));
    registration.Revision = HID_REVISION;
    registration.DriverObject = Driver;
    registration.RegistryPath = Settings;
    registration.DeviceExtensionSize = sizeof(INPUT);
    registration.DevicesArePolled = FALSE;
    status = HidRegisterMinidriver(&registration);
    Told(STEP_BEGAN, (ULONG)status);
    return status;
}
