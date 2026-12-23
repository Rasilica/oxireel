# ff bindings

Thin wrappers that run the `ff` CLI directly (no shell). Binary: `$FF_BIN`, default `ff`.
Both functions take file paths; errors carry ff's stderr.

```python
import ff                       # bindings/ff.py
ff.convert("in.mp4", "out.mp4")
ff.probe("in.mp4")              # -> dict; raises ff.FFError on failure
```

```js
const ff = require("./ff.js");
ff.convert("in.mp4", "out.mp4");
ff.probe("in.mp4");             // -> object; throws Error / TypeError
```

```c
#include "ff.h"                 // POSIX, header-only
char json[512];
ff_convert("in.mp4", "out.mp4");        // 0 ok, >0 ff exit status, -1 failure
ff_probe("in.mp4", json, sizeof json);  // NUL-terminated JSON line
```

Tests (use `tests/fake_ff.sh`, no real ff needed), from `bindings/tests`:

```sh
python3 test_ff.py
node --test test_ff.js
cc -DFAKE_FF=\"$PWD/fake_ff.sh\" test_ff.c -o /tmp/t && /tmp/t
```
