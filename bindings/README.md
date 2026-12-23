# oxireel bindings

Thin wrappers that run the `oxireel` CLI directly (no shell). Binary: `$OXIREEL_BIN`, default `oxireel`.
Both functions take file paths; errors carry oxireel's stderr.

```python
import oxireel                       # bindings/oxireel.py
oxireel.convert("in.mp4", "out.mp4")
oxireel.probe("in.mp4")              # -> dict; raises oxireel.OxireelError on failure
```

```js
const oxireel = require("./oxireel.js");
oxireel.convert("in.mp4", "out.mp4");
oxireel.probe("in.mp4");             // -> object; throws Error / TypeError
```

```c
#include "oxireel.h"                 // POSIX, header-only
char json[512];
oxireel_convert("in.mp4", "out.mp4");        // 0 ok, >0 oxireel exit status, -1 failure
oxireel_probe("in.mp4", json, sizeof json);  // NUL-terminated JSON line
```

Tests (use `tests/fake_oxireel.sh`, no real oxireel needed), from `bindings/tests`:

```sh
python3 test_oxireel.py
node --test test_oxireel.js
cc -DFAKE_OXIREEL=\"$PWD/fake_oxireel.sh\" test_oxireel.c -o /tmp/t && /tmp/t
```
