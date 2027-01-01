; ULONG DswAsk(ULONG64 What, ULONG64 At, ULONG64 Length, PVOID Memory)
;
; The process that runs the kernel reads what is asked in the registers that a function gets them in, and answers in the
; one that a function answers in. No device ever had this port, and nothing is at it on any other computer.

PORT EQU 0E6h

.code

DswAsk PROC
    in      eax, PORT
    ret
DswAsk ENDP

; ULONG DswAskLink(ULONG64 What, ULONG64 Nothing, ULONG64 Length, PVOID Memory)
;
; The same for the messages between a program of the guest and the host, by a port of their own.

LINK_PORT EQU 0E9h

DswAskLink PROC
    in      eax, LINK_PORT
    ret
DswAskLink ENDP

END
