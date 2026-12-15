"""Python runs this when it starts, in pytest and in every Python process a test starts.

It is the one moment after the `.pth` files of editable installs and before any code of the
project. Chaos saves it as `sitecustomize.py` in a folder that is first on PYTHONPATH.
"""

import os
import sys

# Both right now: the program may change its environment before it loads the audited file.
import chaos_imports
import chaos_runtime

chaos_imports.install()
if "CHAOS_SESSION" in os.environ:
    # Only pytest itself: what it imports, and in which environment, is what a waiting
    # process can import ahead of the sessions for mutants that work while loading.
    import chaos_warm

    chaos_warm.record()
if chaos_imports.original_is_importable():
    # Otherwise a start of `python -I` is harmless, and no reason to distrust a job. Also in
    # the processes that tests start, because those can start others.
    import chaos_starts

    chaos_starts.watch()

# The environment may have a `sitecustomize` of its own, which this one hides. Afterwards
# the folder goes to the end of the path, where it cannot hide anything else.
_here = os.path.dirname(os.path.abspath(__file__))
_this = sys.modules.pop("sitecustomize", None)
sys.path[:] = [entry for entry in sys.path if entry != _here]
try:
    import sitecustomize
except ImportError as error:
    if error.name != "sitecustomize":
        raise
finally:
    sys.path.append(_here)
    if _this is not None:
        sys.modules.setdefault("sitecustomize", _this)
