# Recorded ConPTY redraws

Recorded on Windows 11 build 26200 with a local ConPTY and pwsh 7.6.5 without settings: 160 lines `R40-IDLE-NNN`, then the window grows from 52×15 to 64×17 and goes back to 52×15. A diagnostic program printed all of the content.

The three `.vt` files hold the first output, the redraw after growing and the redraw after shrinking. A test has to resize the engine first and then feed the matching file. All 160 lines have to survive.

| File | Bytes | SHA-256 |
|---|---:|---|
| conpty-history-initial.vt | 4152 | 3a4a40a168a3bdb125b1f35fef63a262edb3eefda82f7288e350fb659a329304 |
| conpty-history-expanded.vt | 454 | 406999ac18507c8c7e05810e0d4f9998f5a61cc43aca3ab7c42e2f149a0c818d |
| conpty-history-returned.vt | 430 | 2a7a4d9e967237c48250e886ee0040401060058ba2b27122933d72d85b5a5bc5 |
