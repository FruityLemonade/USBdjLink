! SPDX-License-Identifier: GPL-2.0-or-later
! browse (CDJ-350): the hook at 0x0C0AFB5A inside finish_results (0x0C0AFA30)
! is entered from the trampoline with r4 = the saved r0..r7 and r5 = r15.
! The results object is in r12 there (callee-saved, untouched by the
! trampoline): pass it to browse_sort_results as the third argument.
        .text
        .global _browse_results_hook
        .align  1
_browse_results_hook:
        mov.l   1f,r1
        jmp     @r1
        mov     r12,r6
        .align  2
1:      .long   _browse_sort_results
