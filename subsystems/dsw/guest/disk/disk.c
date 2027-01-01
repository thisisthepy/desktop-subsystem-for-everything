/* The guest's system disk: a storage driver whose disk is what the kernel's process says it is.
 *
 * There is no hardware and nothing that looks like some. Windows' own port driver (Storport) takes the requests, and
 * this one hands each to the process that runs the kernel, by one instruction. When that comes back the request is done,
 * so nothing waits for an interrupt and nobody asks again.
 *
 * It also carries messages between the system's own programs and the host. Storport has a request for just that, which
 * waits in the driver until it has something to tell (IOCTL_MINIPORT_PROCESS_SERVICE_IRP), so there is no driver more. A
 * message of a program goes to the process at once. One for a program comes when the program's request is there, and where
 * there is none yet, the interrupt of our input's device tells of it (guest/input), by a callback of the kernel's.
 */

#include <ntifs.h>
#include <storport.h>
#include <srbhelper.h>

/* What the process is asked for. The numbers are those of kernel/nt/src/disk.rs. */
#define ASK_ABOUT 0
#define ASK_READ 1
#define ASK_WRITE 2
#define ASK_KEEP 3
#define ASK_FORGET 4

/* What it is asked with, and 0 for what it did. */
ULONG DswAsk(ULONG64 What, ULONG64 At, ULONG64 Length, PVOID Memory);

/* What the process is asked for of messages, and what a program's request begins with. The numbers are those of
 * kernel/nt/src/link.rs and guest/link. */
#define LINK_OPEN 0
#define LINK_SEND 1
#define LINK_NEXT 2
#define LINK_CLOSE 3

/* What it answers, but for the length of the next message. */
#define LINK_DONE 0
#define LINK_LATER 1
#define LINK_OVER 0xFFFFFFFDul
#define LINK_TOO_LONG 0xFFFFFFFEul

ULONG DswAskLink(ULONG64 What, ULONG64 Nothing, ULONG64 Length, PVOID Memory);

/* 'DSWL', and the longest message. */
#define LINK_MARK 0x4C575344ul
#define LINK_LONGEST (512 * 1024)

/* What a request begins with. Behind it is the message that is said. The next message is given back from the beginning. */
typedef struct _LINK_HEAD {
    ULONG Mark;
    ULONG What;
} LINK_HEAD, *PLINK_HEAD;

#define BLOCK 512
/* As much as the memory manager reads in one go, and more than it writes. */
#define LONGEST (1024 * 1024)
/* How many stretches of blocks may be told of at once that nobody needs. */
#define STRETCHES 256
/* The bit of a write that is to be sure when it is done. */
#define FORCED 0x08

typedef struct _ABOUT {
    /* How many bytes the disk has, and what tells it from others: the same as its list of partitions says. */
    ULONG64 Length;
    UCHAR Id[16];
} ABOUT, *PABOUT;

typedef struct _DISK {
    ABOUT About;
    /* The requests of programs that wait, each kind in its order, and what guards their list. */
    IO_CSQ Queue;
    LIST_ENTRY Waiting;
    KSPIN_LOCK QueueLock;
    /* The program that messages are with, by the file that it opened, and what guards it while the process is asked: a
     * message is never one of a program that another one took the place of. */
    KSPIN_LOCK OwnerLock;
    PFILE_OBJECT Owner;
    /* Somebody goes through them, and is to do it once more. */
    KSPIN_LOCK Lock;
    BOOLEAN IsBusy;
    BOOLEAN Again;
    /* The kernel's callback that tells that the process has something, and that it is heard. */
    LONG HasCallback;
    PCALLBACK_OBJECT Callback;
    PVOID Heard;
} DISK, *PDISK;

DRIVER_INITIALIZE DriverEntry;
HW_INITIALIZE DiskInitialize;
HW_STARTIO DiskStartIo;
HW_RESET_BUS DiskResetBus;
HW_ADAPTER_CONTROL DiskControl;
HW_FREE_ADAPTER_RESOURCES DiskFree;
VIRTUAL_HW_FIND_ADAPTER DiskFind;
HW_PROCESS_SERVICE_REQUEST LinkRequest;
HW_COMPLETE_SERVICE_IRP LinkEnd;
CALLBACK_FUNCTION LinkHeard;
IO_CSQ_INSERT_IRP_EX LinkInsert;
IO_CSQ_REMOVE_IRP LinkRemove;
IO_CSQ_PEEK_NEXT_IRP LinkPeek;
IO_CSQ_ACQUIRE_LOCK LinkAcquire;
IO_CSQ_RELEASE_LOCK LinkRelease;
IO_CSQ_COMPLETE_CANCELED_IRP LinkCancel;

/* The list of requests, in the form that Windows has for one whose parts may be taken back at any time, as when the program
 * ends. What a request asks for is in its head, which no program can change any more. */

#define DISK_OF(queue) CONTAINING_RECORD(queue, DISK, Queue)
#define FIRST ((PVOID)1)

static ULONG
Asks(_In_ PIRP Irp)
{
    return ((PLINK_HEAD)Irp->AssociatedIrp.SystemBuffer)->What;
}

static VOID
LinkDone(_In_ PDISK Disk, _In_ PIRP Irp, _In_ NTSTATUS Status, _In_ ULONG Length)
{
    Irp->IoStatus.Status = Status;
    Irp->IoStatus.Information = Length;
    (VOID)StorPortCompleteServiceIrp(Disk, Irp);
}

NTSTATUS
LinkInsert(_In_ PIO_CSQ Queue, _In_ PIRP Irp, _In_ PVOID Where)
{
    PLIST_ENTRY list = &DISK_OF(Queue)->Waiting;

    if (Where == FIRST) {
        InsertHeadList(list, &Irp->Tail.Overlay.ListEntry);
    } else {
        InsertTailList(list, &Irp->Tail.Overlay.ListEntry);
    }
    return STATUS_SUCCESS;
}

VOID
LinkRemove(_In_ PIO_CSQ Queue, _In_ PIRP Irp)
{
    UNREFERENCED_PARAMETER(Queue);
    RemoveEntryList(&Irp->Tail.Overlay.ListEntry);
}

/* The next one behind `Irp` that asks for what `Which` points to, or any. */
PIRP
LinkPeek(_In_ PIO_CSQ Queue, _In_ PIRP Irp, _In_ PVOID Which)
{
    PLIST_ENTRY head = &DISK_OF(Queue)->Waiting;
    PLIST_ENTRY next = Irp == NULL ? head->Flink : Irp->Tail.Overlay.ListEntry.Flink;

    for (; next != head; next = next->Flink) {
        PIRP irp = CONTAINING_RECORD(next, IRP, Tail.Overlay.ListEntry);

        if (Which == NULL || Asks(irp) == *(const ULONG *)Which) {
            return irp;
        }
    }
    return NULL;
}

_IRQL_raises_(DISPATCH_LEVEL)
_Acquires_lock_(DISK_OF(Queue)->QueueLock)
VOID
LinkAcquire(_In_ PIO_CSQ Queue, _Out_ PKIRQL Irql)
{
    KeAcquireSpinLock(&DISK_OF(Queue)->QueueLock, Irql);
}

_IRQL_requires_(DISPATCH_LEVEL)
_Releases_lock_(DISK_OF(Queue)->QueueLock)
VOID
LinkRelease(_In_ PIO_CSQ Queue, _In_ KIRQL Irql)
{
    KeReleaseSpinLock(&DISK_OF(Queue)->QueueLock, Irql);
}

/* Asks the process for something of the messages of the program whose request `Irp` is. */
static ULONG
LinkAsk(_Inout_ PDISK Disk, _In_ PIRP Irp, _In_ ULONG What, _In_ ULONG Length, _In_opt_ PVOID Memory)
{
    PFILE_OBJECT file = IoGetCurrentIrpStackLocation(Irp)->FileObject;
    ULONG answer = LINK_OVER;
    KIRQL irql;

    KeAcquireSpinLock(&Disk->OwnerLock, &irql);
    if (What == LINK_OPEN) {
        answer = DswAskLink(What, 0, 0, NULL);
        Disk->Owner = answer == LINK_DONE ? file : NULL;
    } else if (Disk->Owner == file) {
        answer = DswAskLink(What, 0, Length, Memory);
        if (What == LINK_CLOSE) {
            Disk->Owner = NULL;
        }
    }
    KeReleaseSpinLock(&Disk->OwnerLock, irql);
    return answer;
}

/* A request is taken back. That to begin is there as long as its program, so with it the program is gone. */
VOID
LinkCancel(_In_ PIO_CSQ Queue, _In_ PIRP Irp)
{
    PDISK disk = DISK_OF(Queue);

    if (Asks(Irp) == LINK_OPEN) {
        (VOID)LinkAsk(disk, Irp, LINK_CLOSE, 0, NULL);
    }
    LinkDone(disk, Irp, STATUS_CANCELLED, 0);
}

/* Whoever waits hears that it is over. */
static VOID
LinkFlush(_Inout_ PDISK Disk, _In_ NTSTATUS Status)
{
    PIRP irp;

    while ((irp = IoCsqRemoveNextIrp(&Disk->Queue, NULL)) != NULL) {
        LinkDone(Disk, irp, Status, 0);
    }
}

/* Hands one request to the process. Whether it is done: another one waits. */
static BOOLEAN
LinkServe(_In_ PDISK Disk, _In_ PIRP Irp)
{
    const IO_STACK_LOCATION *stack = IoGetCurrentIrpStackLocation(Irp);
    PUCHAR buffer = Irp->AssociatedIrp.SystemBuffer;
    ULONG answer;

    if (Asks(Irp) == LINK_SEND) {
        ULONG length = stack->Parameters.DeviceIoControl.InputBufferLength - sizeof(LINK_HEAD);

        answer = LinkAsk(Disk, Irp, LINK_SEND, length, buffer + sizeof(LINK_HEAD));
        if (answer == LINK_LATER) {
            return FALSE;
        }
        LinkDone(
            Disk, Irp,
            answer == LINK_DONE   ? STATUS_SUCCESS
            : answer == LINK_OVER ? STATUS_CONNECTION_DISCONNECTED
                                  : STATUS_INVALID_PARAMETER,
            0);
        return TRUE;
    }
    answer = LinkAsk(Disk, Irp, LINK_NEXT, stack->Parameters.DeviceIoControl.OutputBufferLength, buffer);
    if (answer == 0) {
        return FALSE;
    }
    if (answer <= stack->Parameters.DeviceIoControl.OutputBufferLength) {
        LinkDone(Disk, Irp, STATUS_SUCCESS, answer);
    } else {
        LinkDone(
            Disk, Irp,
            answer == LINK_OVER       ? STATUS_CONNECTION_DISCONNECTED
            : answer == LINK_TOO_LONG ? STATUS_BUFFER_TOO_SMALL
                                      : STATUS_INVALID_PARAMETER,
            0);
    }
    return TRUE;
}

/* Goes through the requests that wait, those of each kind in their order, until one is to wait on. Whoever comes meanwhile
 * has it go through them once more, so that nothing is missed that came after the process was asked. */
static VOID
LinkGoOn(_Inout_ PDISK Disk)
{
    static const ULONG kinds[] = {LINK_SEND, LINK_NEXT};
    KIRQL irql;
    ULONG index;

    KeAcquireSpinLock(&Disk->Lock, &irql);
    if (Disk->IsBusy) {
        Disk->Again = TRUE;
        KeReleaseSpinLock(&Disk->Lock, irql);
        return;
    }
    Disk->IsBusy = TRUE;
    do {
        Disk->Again = FALSE;
        KeReleaseSpinLock(&Disk->Lock, irql);
        for (index = 0; index < RTL_NUMBER_OF(kinds); index++) {
            PIRP irp;

            while ((irp = IoCsqRemoveNextIrp(&Disk->Queue, (PVOID)&kinds[index])) != NULL) {
                if (!LinkServe(Disk, irp)) {
                    /* It goes back to where it was. One that was taken back meanwhile ends there. */
                    (VOID)IoCsqInsertIrpEx(&Disk->Queue, irp, NULL, FIRST);
                    break;
                }
            }
        }
        KeAcquireSpinLock(&Disk->Lock, &irql);
    } while (Disk->Again);
    Disk->IsBusy = FALSE;
    KeReleaseSpinLock(&Disk->Lock, irql);
}

/* The process has something, or room. */
VOID
LinkHeard(_In_opt_ PVOID Context, _In_opt_ PVOID One, _In_opt_ PVOID Other)
{
    UNREFERENCED_PARAMETER(One);
    UNREFERENCED_PARAMETER(Other);
    if (Context != NULL) {
        LinkGoOn(Context);
    }
}

/* Whether the program that asks is one of the system's own: it runs as the system itself. The device lets every
 * administrator in, and what the host is told is not for each of his programs to say or to hear. */
static BOOLEAN
IsSystems(_In_ PIRP Irp)
{
    static const LUID system = SYSTEM_LUID;
    PEPROCESS process = IoGetRequestorProcess(Irp);
    PACCESS_TOKEN token;
    LUID whose;
    NTSTATUS status;

    if (process == NULL) {
        return FALSE;
    }
    token = PsReferencePrimaryToken(process);
    status = SeQueryAuthenticationIdToken(token, &whose);
    PsDereferencePrimaryToken(token);
    return NT_SUCCESS(status) && RtlEqualLuid(&whose, &system);
}

/* Has what the input's driver tells come here, from the first program on. */
static NTSTATUS
LinkHear(_Inout_ PDISK Disk)
{
    UNICODE_STRING name = RTL_CONSTANT_STRING(L"\\Callback\\DswLink");
    OBJECT_ATTRIBUTES attributes;
    NTSTATUS status;

    if (InterlockedCompareExchange(&Disk->HasCallback, 1, 0) != 0) {
        return STATUS_SUCCESS;
    }
    InitializeObjectAttributes(&attributes, &name, OBJ_CASE_INSENSITIVE | OBJ_PERMANENT, NULL, NULL);
    status = ExCreateCallback(&Disk->Callback, &attributes, TRUE, TRUE);
    if (NT_SUCCESS(status)) {
        Disk->Heard = ExRegisterCallback(Disk->Callback, LinkHeard, Disk);
        if (Disk->Heard == NULL) {
            ObDereferenceObject(Disk->Callback);
            status = STATUS_INSUFFICIENT_RESOURCES;
        }
    }
    if (!NT_SUCCESS(status)) {
        Disk->Callback = NULL;
        (VOID)InterlockedExchange(&Disk->HasCallback, 0);
    }
    return status;
}

/* A program asks for something of the link. Windows comes here at the level of programs. */
VOID
LinkRequest(_In_ PVOID Extension, _In_ PVOID Request)
{
    PDISK disk = Extension;
    PIRP irp = Request;
    const IO_STACK_LOCATION *stack = IoGetCurrentIrpStackLocation(irp);
    const LINK_HEAD *head = irp->AssociatedIrp.SystemBuffer;
    ULONG length = stack->Parameters.DeviceIoControl.InputBufferLength;
    NTSTATUS status;

    if (head == NULL || length < sizeof(*head) || head->Mark != LINK_MARK) {
        LinkDone(disk, irp, STATUS_INVALID_PARAMETER, 0);
        return;
    }
    if (!IsSystems(irp)) {
        LinkDone(disk, irp, STATUS_ACCESS_DENIED, 0);
        return;
    }
    switch (head->What) {
    case LINK_OPEN:
        status = LinkHear(disk);
        if (NT_SUCCESS(status) && LinkAsk(disk, irp, LINK_OPEN, 0, NULL) != LINK_DONE) {
            /* The host has nobody for it. */
            status = STATUS_NO_SUCH_DEVICE;
        }
        if (!NT_SUCCESS(status)) {
            LinkDone(disk, irp, status, 0);
            return;
        }
        /* What was before is over. This request waits as long as its program is there. */
        LinkFlush(disk, STATUS_CONNECTION_DISCONNECTED);
        (VOID)IoCsqInsertIrpEx(&disk->Queue, irp, NULL, NULL);
        return;
    case LINK_SEND:
        if (length == sizeof(*head) || length > sizeof(*head) + LINK_LONGEST) {
            LinkDone(disk, irp, STATUS_INVALID_PARAMETER, 0);
            return;
        }
        break;
    case LINK_NEXT:
        if (stack->Parameters.DeviceIoControl.OutputBufferLength == 0 ||
            stack->Parameters.DeviceIoControl.OutputBufferLength > LINK_LONGEST) {
            LinkDone(disk, irp, STATUS_INVALID_PARAMETER, 0);
            return;
        }
        break;
    default:
        LinkDone(disk, irp, STATUS_INVALID_PARAMETER, 0);
        return;
    }
    (VOID)IoCsqInsertIrpEx(&disk->Queue, irp, NULL, NULL);
    LinkGoOn(disk);
}

/* The disk goes: whoever waits for something is told. */
VOID
LinkEnd(_In_ PVOID Extension)
{
    LinkFlush(Extension, STATUS_NO_SUCH_DEVICE);
}

ULONG
DiskFind(
    _In_ PVOID Extension,
    _In_ PVOID Context,
    _In_ PVOID Bus,
    _In_ PVOID Lower,
    _In_ PCHAR Arguments,
    _Inout_ PPORT_CONFIGURATION_INFORMATION Configuration,
    _Out_ PBOOLEAN Again)
{
    PDISK disk = Extension;
    PABOUT about = &disk->About;

    UNREFERENCED_PARAMETER(Context);
    UNREFERENCED_PARAMETER(Bus);
    UNREFERENCED_PARAMETER(Lower);
    UNREFERENCED_PARAMETER(Arguments);

    *Again = FALSE;
    if (DswAsk(ASK_ABOUT, 0, sizeof(*about), about) != 0 || about->Length < BLOCK) {
        return SP_RETURN_NOT_FOUND;
    }
    InitializeListHead(&disk->Waiting);
    KeInitializeSpinLock(&disk->QueueLock);
    KeInitializeSpinLock(&disk->OwnerLock);
    KeInitializeSpinLock(&disk->Lock);
    if (!NT_SUCCESS(IoCsqInitializeEx(
            &disk->Queue, LinkInsert, LinkRemove, LinkPeek, LinkAcquire, LinkRelease, LinkCancel))) {
        return SP_RETURN_ERROR;
    }
    Configuration->VirtualDevice = TRUE;
    Configuration->MaximumTransferLength = LONGEST;
    Configuration->NumberOfPhysicalBreaks = SP_UNINITIALIZED_VALUE;
    Configuration->AlignmentMask = 0;
    Configuration->NumberOfBuses = 1;
    Configuration->MaximumNumberOfTargets = 1;
    Configuration->MaximumNumberOfLogicalUnits = 1;
    Configuration->InitiatorBusId[0] = 1;
    Configuration->ScatterGather = TRUE;
    Configuration->Master = TRUE;
    /* What is written is sure only after the disk is told to keep all. */
    Configuration->CachesData = TRUE;
    Configuration->WmiDataProvider = FALSE;
    Configuration->SynchronizationModel = StorSynchronizeFullDuplex;
    return SP_RETURN_FOUND;
}

BOOLEAN
DiskInitialize(_In_ PVOID Extension)
{
    UNREFERENCED_PARAMETER(Extension);
    return TRUE;
}

BOOLEAN
DiskResetBus(_In_ PVOID Extension, _In_ ULONG Path)
{
    /* No request is ever under way here: each is done when its call comes back. */
    UNREFERENCED_PARAMETER(Extension);
    UNREFERENCED_PARAMETER(Path);
    return TRUE;
}

VOID
DiskFree(_In_ PVOID Extension)
{
    PDISK disk = Extension;

    if (disk->Heard != NULL) {
        ExUnregisterCallback(disk->Heard);
        ObDereferenceObject(disk->Callback);
        disk->Heard = NULL;
        disk->Callback = NULL;
    }
}

SCSI_ADAPTER_CONTROL_STATUS
DiskControl(_In_ PVOID Extension, _In_ SCSI_ADAPTER_CONTROL_TYPE Type, _In_ PVOID Parameters)
{
    UNREFERENCED_PARAMETER(Extension);

    if (Type == ScsiQuerySupportedControlTypes) {
        PSCSI_SUPPORTED_CONTROL_TYPE_LIST list = Parameters;
        ULONG index;

        for (index = 0; index < list->MaxControlType; index++) {
            list->SupportedTypeList[index] = index == ScsiQuerySupportedControlTypes ||
                                             index == ScsiStopAdapter || index == ScsiRestartAdapter;
        }
    }
    return ScsiAdapterControlSuccess;
}

/* Says why a request was not done, in the words of the protocol. */
static UCHAR
Refuse(_In_ PSTORAGE_REQUEST_BLOCK Srb, _In_ UCHAR Key, _In_ UCHAR Code)
{
    PSENSE_DATA sense = SrbGetSenseInfoBuffer(Srb);
    UCHAR length = SrbGetSenseInfoBufferLength(Srb);

    SrbSetScsiStatus(Srb, SCSISTAT_CHECK_CONDITION);
    if (sense == NULL || length < sizeof(*sense)) {
        return SRB_STATUS_ERROR;
    }
    RtlZeroMemory(sense, sizeof(*sense));
    sense->ErrorCode = SCSI_SENSE_ERRORCODE_FIXED_CURRENT;
    sense->Valid = 1;
    sense->SenseKey = Key;
    sense->AdditionalSenseLength = sizeof(*sense) - FIELD_OFFSET(SENSE_DATA, CommandSpecificInformation);
    sense->AdditionalSenseCode = Code;
    return SRB_STATUS_ERROR | SRB_STATUS_AUTOSENSE_VALID;
}

/* Gives back as much of an answer as was asked for. */
static UCHAR
Answer(_Inout_ PSTORAGE_REQUEST_BLOCK Srb, _In_reads_bytes_(Length) const VOID *Bytes, _In_ ULONG Length)
{
    PVOID into = SrbGetDataBuffer(Srb);
    ULONG room = SrbGetDataTransferLength(Srb);

    if (into == NULL || room == 0) {
        return SRB_STATUS_INVALID_REQUEST;
    }
    RtlZeroMemory(into, room);
    RtlCopyMemory(into, Bytes, min(room, Length));
    SrbSetDataTransferLength(Srb, min(room, Length));
    return SRB_STATUS_SUCCESS;
}

static UCHAR
Inquiry(_In_ const ABOUT *About, _Inout_ PSTORAGE_REQUEST_BLOCK Srb, _In_ const CDB *Cdb)
{
    static const UCHAR pages[] = {
        VPD_SUPPORTED_PAGES, VPD_SERIAL_NUMBER, VPD_DEVICE_IDENTIFIERS, VPD_BLOCK_LIMITS,
        VPD_BLOCK_DEVICE_CHARACTERISTICS, VPD_LOGICAL_BLOCK_PROVISIONING};
    static const CHAR digits[] = "0123456789ABCDEF";
    UCHAR page[64];
    ULONG index;

    if (Cdb->CDB6INQUIRY3.EnableVitalProductData == 0) {
        INQUIRYDATA data;

        RtlZeroMemory(&data, sizeof(data));
        data.DeviceType = DIRECT_ACCESS_DEVICE;
        data.Versions = 6;
        data.ResponseDataFormat = 2;
        data.AdditionalLength = INQUIRYDATABUFFERSIZE - RTL_SIZEOF_THROUGH_FIELD(INQUIRYDATA, AdditionalLength);
        data.CommandQueue = 1;
        RtlCopyMemory(data.VendorId, "DSX     ", sizeof(data.VendorId));
        RtlCopyMemory(data.ProductId, "System disk     ", sizeof(data.ProductId));
        RtlCopyMemory(data.ProductRevisionLevel, "1   ", sizeof(data.ProductRevisionLevel));
        return Answer(Srb, &data, INQUIRYDATABUFFERSIZE);
    }

    /* Each page begins with the kind of the device, its own number, and how much is behind that. */
    RtlZeroMemory(page, sizeof(page));
    page[1] = Cdb->CDB6INQUIRY3.PageCode;
    switch (Cdb->CDB6INQUIRY3.PageCode) {
    case VPD_SUPPORTED_PAGES:
        page[3] = sizeof(pages);
        RtlCopyMemory(page + 4, pages, sizeof(pages));
        break;
    case VPD_SERIAL_NUMBER:
        page[3] = 2 * sizeof(About->Id);
        for (index = 0; index < sizeof(About->Id); index++) {
            page[4 + 2 * index] = digits[About->Id[index] >> 4];
            page[5 + 2 * index] = digits[About->Id[index] & 15];
        }
        break;
    case VPD_DEVICE_IDENTIFIERS:
        /* One, that a maker gives: his name and what he likes. */
        page[3] = 4 + 8 + sizeof(About->Id);
        page[4] = VpdCodeSetBinary;
        page[5] = VpdIdentifierTypeVendorId;
        page[7] = 8 + sizeof(About->Id);
        RtlCopyMemory(page + 8, "DSX     ", 8);
        RtlCopyMemory(page + 16, About->Id, sizeof(About->Id));
        break;
    case VPD_BLOCK_LIMITS:
        page[3] = 0x3C;
        *(ULONG UNALIGNED *)(page + 8) = RtlUlongByteSwap(LONGEST / BLOCK);
        /* What may be forgotten at once: any number of blocks, in so many stretches, each of whole pages. */
        *(ULONG UNALIGNED *)(page + 20) = MAXULONG;
        *(ULONG UNALIGNED *)(page + 24) = RtlUlongByteSwap(STRETCHES);
        *(ULONG UNALIGNED *)(page + 28) = RtlUlongByteSwap(PAGE_SIZE / BLOCK);
        break;
    case VPD_BLOCK_DEVICE_CHARACTERISTICS:
        /* It does not turn: nothing is won by reading in an order. */
        page[3] = 0x3C;
        page[5] = 1;
        break;
    case VPD_LOGICAL_BLOCK_PROVISIONING:
        /* Blocks that nobody needs can be told of, and are zeros then. Nothing is taken before it is written. */
        page[3] = 4;
        page[5] = 0x80 | 0x04;
        page[6] = 2;
        break;
    default:
        return Refuse(Srb, SCSI_SENSE_ILLEGAL_REQUEST, SCSI_ADSENSE_INVALID_CDB);
    }
    return Answer(Srb, page, 4 + page[3]);
}

static UCHAR
Capacity(_In_ const ABOUT *About, _Inout_ PSTORAGE_REQUEST_BLOCK Srb, _In_ BOOLEAN IsLong)
{
    ULONG64 last = About->Length / BLOCK - 1;

    if (IsLong) {
        READ_CAPACITY16_DATA data;

        RtlZeroMemory(&data, sizeof(data));
        data.LogicalBlockAddress.QuadPart = (LONGLONG)RtlUlonglongByteSwap(last);
        data.BytesPerBlock = RtlUlongByteSwap(BLOCK);
        /* A page of memory is eight blocks here: 2 to the power of 3. */
        data.LogicalPerPhysicalExponent = 3;
        data.LBPME = 1;
        data.LBPRZ = 1;
        return Answer(Srb, &data, sizeof(data));
    } else {
        READ_CAPACITY_DATA data;

        data.LogicalBlockAddress = RtlUlongByteSwap((ULONG)min(last, MAXULONG));
        data.BytesPerBlock = RtlUlongByteSwap(BLOCK);
        return Answer(Srb, &data, sizeof(data));
    }
}

/* What the disk says of how it works. */
static UCHAR
Mode(_Inout_ PSTORAGE_REQUEST_BLOCK Srb, _In_ const CDB *Cdb, _In_ BOOLEAN IsLong)
{
    UCHAR page = Cdb->MODE_SENSE.PageCode;
    UCHAR data[sizeof(MODE_PARAMETER_HEADER10) + sizeof(MODE_CACHING_PAGE)];
    ULONG head = IsLong ? sizeof(MODE_PARAMETER_HEADER10) : sizeof(MODE_PARAMETER_HEADER);
    ULONG length = head;

    RtlZeroMemory(data, sizeof(data));
    if (page == MODE_PAGE_CACHING || page == MODE_SENSE_RETURN_ALL) {
        PMODE_CACHING_PAGE caching = (PMODE_CACHING_PAGE)(data + head);

        caching->PageCode = MODE_PAGE_CACHING;
        caching->PageLength = sizeof(*caching) - 2;
        caching->WriteCacheEnable = 1;
        length += sizeof(*caching);
    }
    if (IsLong) {
        PMODE_PARAMETER_HEADER10 header = (PMODE_PARAMETER_HEADER10)data;

        header->ModeDataLength[1] = (UCHAR)(length - 2);
        header->DeviceSpecificParameter = MODE_DSP_FUA_SUPPORTED;
    } else {
        PMODE_PARAMETER_HEADER header = (PMODE_PARAMETER_HEADER)data;

        header->ModeDataLength = (UCHAR)(length - 1);
        header->DeviceSpecificParameter = MODE_DSP_FUA_SUPPORTED;
    }
    return Answer(Srb, data, length);
}

static UCHAR
Units(_Inout_ PSTORAGE_REQUEST_BLOCK Srb)
{
    /* How long the list is, and one unit whose number is 0. */
    static const UCHAR list[16] = {0, 0, 0, 8};

    return Answer(Srb, list, sizeof(list));
}

/* Has all that was written be kept. */
static UCHAR
Keep(_Inout_ PSTORAGE_REQUEST_BLOCK Srb)
{
    if (DswAsk(ASK_KEEP, 0, 0, NULL) != 0) {
        return Refuse(Srb, SCSI_SENSE_MEDIUM_ERROR, SCSI_ADSENSE_WRITE_ERROR);
    }
    return SRB_STATUS_SUCCESS;
}

/* Reads or writes, by what the process is asked. */
static UCHAR
Move(
    _In_ PVOID Extension,
    _In_ const ABOUT *About,
    _Inout_ PSTORAGE_REQUEST_BLOCK Srb,
    _In_ ULONG What,
    _In_ ULONG64 Block,
    _In_ ULONG Count)
{
    ULONG64 blocks = About->Length / BLOCK;
    PVOID memory;

    if (Block > blocks || Count > blocks - Block) {
        return Refuse(Srb, SCSI_SENSE_ILLEGAL_REQUEST, SCSI_ADSENSE_ILLEGAL_BLOCK);
    }
    if (Count == 0) {
        return SRB_STATUS_SUCCESS;
    }
    if ((ULONG64)Count * BLOCK != SrbGetDataTransferLength(Srb)) {
        return SRB_STATUS_INVALID_REQUEST;
    }
    /* Whole pages, and one address for all of them. The process finds each page by the guest's own tables. */
    if (StorPortGetSystemAddress(Extension, (PSCSI_REQUEST_BLOCK)Srb, &memory) != STOR_STATUS_SUCCESS) {
        return SRB_STATUS_INSUFFICIENT_RESOURCES;
    }
    if (DswAsk(What, Block * BLOCK, (ULONG64)Count * BLOCK, memory) != 0) {
        return Refuse(
            Srb, SCSI_SENSE_MEDIUM_ERROR,
            What == ASK_READ ? SCSI_ADSENSE_UNRECOVERED_ERROR : SCSI_ADSENSE_WRITE_ERROR);
    }
    return SRB_STATUS_SUCCESS;
}

/* Tells of blocks that nobody needs any more: a list of where they are and how many. */
static UCHAR
Forget(_In_ const ABOUT *About, _Inout_ PSTORAGE_REQUEST_BLOCK Srb)
{
    const UCHAR *list = SrbGetDataBuffer(Srb);
    ULONG room = SrbGetDataTransferLength(Srb);
    ULONG64 blocks = About->Length / BLOCK;
    ULONG length;
    ULONG at;

    if (room == 0) {
        return SRB_STATUS_SUCCESS;
    }
    if (list == NULL || room < 8) {
        return Refuse(Srb, SCSI_SENSE_ILLEGAL_REQUEST, SCSI_ADSENSE_INVALID_FIELD_PARAMETER_LIST);
    }
    length = min(room - 8, (ULONG)RtlUshortByteSwap(*(const USHORT UNALIGNED *)(list + 2)));
    for (at = 8; at + 16 <= 8 + length; at += 16) {
        ULONG64 block = RtlUlonglongByteSwap(*(const ULONG64 UNALIGNED *)(list + at));
        ULONG count = RtlUlongByteSwap(*(const ULONG UNALIGNED *)(list + at + 8));

        if (block > blocks || count > blocks - block) {
            return Refuse(Srb, SCSI_SENSE_ILLEGAL_REQUEST, SCSI_ADSENSE_ILLEGAL_BLOCK);
        }
        if (count != 0 && DswAsk(ASK_FORGET, block * BLOCK, (ULONG64)count * BLOCK, NULL) != 0) {
            return Refuse(Srb, SCSI_SENSE_MEDIUM_ERROR, SCSI_ADSENSE_WRITE_ERROR);
        }
    }
    return SRB_STATUS_SUCCESS;
}

static UCHAR
Command(_In_ PVOID Extension, _Inout_ PSTORAGE_REQUEST_BLOCK Srb)
{
    const ABOUT *about = &((PDISK)Extension)->About;
    const CDB *cdb = SrbGetCdb(Srb);
    ULONG what = ASK_READ;
    ULONG64 block;
    ULONG count;
    UCHAR status;

    if (SrbGetPathId(Srb) != 0 || SrbGetTargetId(Srb) != 0 || SrbGetLun(Srb) != 0) {
        return SRB_STATUS_NO_DEVICE;
    }
    if (cdb == NULL) {
        return SRB_STATUS_INVALID_REQUEST;
    }
    SrbSetScsiStatus(Srb, SCSISTAT_GOOD);
    switch (cdb->AsByte[0]) {
    case SCSIOP_TEST_UNIT_READY:
    case SCSIOP_START_STOP_UNIT:
    case SCSIOP_MEDIUM_REMOVAL:
    case SCSIOP_VERIFY:
    case SCSIOP_VERIFY16:
        return SRB_STATUS_SUCCESS;
    case SCSIOP_INQUIRY:
        return Inquiry(about, Srb, cdb);
    case SCSIOP_READ_CAPACITY:
        return Capacity(about, Srb, FALSE);
    case SCSIOP_SERVICE_ACTION_IN16:
        if (cdb->READ_CAPACITY16.ServiceAction == SERVICE_ACTION_READ_CAPACITY16) {
            return Capacity(about, Srb, TRUE);
        }
        return Refuse(Srb, SCSI_SENSE_ILLEGAL_REQUEST, SCSI_ADSENSE_INVALID_CDB);
    case SCSIOP_REPORT_LUNS:
        return Units(Srb);
    case SCSIOP_MODE_SENSE:
        return Mode(Srb, cdb, FALSE);
    case SCSIOP_MODE_SENSE10:
        return Mode(Srb, cdb, TRUE);
    case SCSIOP_SYNCHRONIZE_CACHE:
    case SCSIOP_SYNCHRONIZE_CACHE16:
        return Keep(Srb);
    case SCSIOP_UNMAP:
        return Forget(about, Srb);
    case SCSIOP_WRITE:
    case SCSIOP_READ:
        if (cdb->AsByte[0] == SCSIOP_WRITE) {
            what = ASK_WRITE;
        }
        block = RtlUlongByteSwap(*(const ULONG UNALIGNED *)(cdb->AsByte + 2));
        count = RtlUshortByteSwap(*(const USHORT UNALIGNED *)(cdb->AsByte + 7));
        status = Move(Extension, about, Srb, what, block, count);
        break;
    case SCSIOP_WRITE16:
    case SCSIOP_READ16:
        if (cdb->AsByte[0] == SCSIOP_WRITE16) {
            what = ASK_WRITE;
        }
        block = RtlUlonglongByteSwap(*(const ULONG64 UNALIGNED *)(cdb->AsByte + 2));
        count = RtlUlongByteSwap(*(const ULONG UNALIGNED *)(cdb->AsByte + 10));
        status = Move(Extension, about, Srb, what, block, count);
        break;
    default:
        return Refuse(Srb, SCSI_SENSE_ILLEGAL_REQUEST, SCSI_ADSENSE_ILLEGAL_COMMAND);
    }
    /* A write may ask to be sure at once. */
    if (what == ASK_WRITE && status == SRB_STATUS_SUCCESS && (cdb->AsByte[1] & FORCED) != 0) {
        return Keep(Srb);
    }
    return status;
}

BOOLEAN
DiskStartIo(_In_ PVOID Extension, _In_ PSCSI_REQUEST_BLOCK Request)
{
    PSTORAGE_REQUEST_BLOCK srb = (PSTORAGE_REQUEST_BLOCK)Request;
    UCHAR status;

    switch (SrbGetSrbFunction(srb)) {
    case SRB_FUNCTION_EXECUTE_SCSI:
        status = Command(Extension, srb);
        break;
    case SRB_FUNCTION_FLUSH:
    case SRB_FUNCTION_SHUTDOWN:
        status = Keep(srb);
        break;
    case SRB_FUNCTION_RESET_BUS:
    case SRB_FUNCTION_RESET_DEVICE:
    case SRB_FUNCTION_RESET_LOGICAL_UNIT:
    case SRB_FUNCTION_PNP:
    case SRB_FUNCTION_POWER:
        status = SRB_STATUS_SUCCESS;
        break;
    default:
        status = SRB_STATUS_INVALID_REQUEST;
        break;
    }
    SrbSetSrbStatus(srb, status);
    StorPortNotification(RequestComplete, Extension, Request);
    return TRUE;
}

NTSTATUS
DriverEntry(_In_ PDRIVER_OBJECT Driver, _In_ PUNICODE_STRING Settings)
{
    VIRTUAL_HW_INITIALIZATION_DATA data;

    RtlZeroMemory(&data, sizeof(data));
    data.HwInitializationDataSize = sizeof(data);
    data.AdapterInterfaceType = Internal;
    data.HwInitialize = DiskInitialize;
    data.HwStartIo = DiskStartIo;
    data.HwFindAdapter = DiskFind;
    data.HwResetBus = DiskResetBus;
    data.HwAdapterControl = DiskControl;
    data.HwFreeAdapterResources = DiskFree;
    data.HwProcessServiceRequest = LinkRequest;
    data.HwCompleteServiceIrp = LinkEnd;
    data.DeviceExtensionSize = sizeof(DISK);
    data.MapBuffers = STOR_MAP_NON_READ_WRITE_BUFFERS;
    data.TaggedQueuing = TRUE;
    data.AutoRequestSense = TRUE;
    data.MultipleRequestPerLu = TRUE;
    return StorPortInitialize(Driver, Settings, (PHW_INITIALIZATION_DATA)&data, NULL);
}
