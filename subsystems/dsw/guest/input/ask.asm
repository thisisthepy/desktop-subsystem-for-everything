; ULONG DswAskInput(ULONG64 What, ULONG64 One, ULONG64 Other, PVOID Memory)
;
; As that of the disk (guest/disk/ask.asm), by a port of its own.

PORT EQU 0E8h

.code

DswAskInput PROC
    in      eax, PORT
    ret
DswAskInput ENDP

END
