; ULONG DswAskScreen(ULONG64 What, ULONG64 One, ULONG64 Other, PVOID Memory)
;
; As that of the disk (guest/disk/ask.asm), by a port of its own.

PORT EQU 0E7h

.code

DswAskScreen PROC
    in      eax, PORT
    ret
DswAskScreen ENDP

END
