// A probe that never answers: blocked for good, stopped at its timeout and refused.
Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0);
