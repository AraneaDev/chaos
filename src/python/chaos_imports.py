"""Makes Python load the project from the sandbox, and the audited file with its own lines.

An editable install points at the original project, through a `.pth` file or through a
finder that maps names to paths. Without this module the tests would run the original code.
"""

import ast
import importlib.machinery
import importlib.util
import json
import os
import sys
import warnings

_HERE = os.path.dirname(os.path.abspath(__file__))

with open(os.path.join(_HERE, "chaos-config.json"), encoding="utf-8") as _file:
    _config = json.load(_file)

_ORIGINAL = os.path.normpath(_config["original"])
_COPY = os.path.normpath(_config["copy"])
_ROOT = os.path.normpath(_config["root"])
_AUDITED = os.path.normpath(_config["file"])
_AUDITED_REAL = os.path.realpath(_AUDITED)
_LINE_MAP = _config["line_map"]


def _inside(path, folder):
    return path == folder or path.startswith(folder.rstrip(os.sep) + os.sep)


# An interpreter inside the project that is not a virtual environment, such as conda's.
_PREFIXES = {
    prefix
    for prefix in map(os.path.realpath, (sys.prefix, sys.exec_prefix, sys.base_prefix))
    if prefix != _ORIGINAL and _inside(prefix, _ORIGINAL)
}


def moved(path):
    """The place in the sandbox for a path in the original project, else `path` itself.

    Virtual environments and node_modules are not in the sandbox and stay where they are.
    """
    if not isinstance(path, str) or not os.path.isabs(path):
        return path
    # As written first: `.venv` can be a link to a folder elsewhere. Then the real path,
    # because the project itself can be reached through a link.
    for candidate in (os.path.normpath(path), os.path.realpath(path)):
        # The sandbox can lie inside the project, so this comes first.
        if _inside(candidate, _COPY):
            return path
        if _inside(candidate, _ORIGINAL):
            if _is_environment(candidate):
                return path
            return os.path.normpath(
                os.path.join(_COPY, os.path.relpath(candidate, _ORIGINAL))
            )
    return path


def _is_environment(path):
    """Whether a path inside the original project lies in an environment folder."""
    folder = _ORIGINAL
    for part in os.path.relpath(path, _ORIGINAL).split(os.sep):
        folder = os.path.join(folder, part)
        if (
            part == "node_modules"
            or folder in _PREFIXES
            or os.path.isfile(os.path.join(folder, "pyvenv.cfg"))
        ):
            return True
    return False


def in_project(path):
    """Whether a path belongs to the project, in the sandbox or not, or to Chaos itself."""
    for candidate in (os.path.normpath(path), os.path.realpath(path)):
        if _inside(candidate, _COPY) or _inside(candidate, _HERE):
            return True
        if _inside(candidate, _ORIGINAL) and not _is_environment(candidate):
            return True
    return False


class _EmptyFolder:
    """The finder for a folder that did not come along to the sandbox."""

    @staticmethod
    def find_spec(name, target=None):
        return None

    @staticmethod
    def invalidate_caches():
        pass


def _path_hook(entry):
    """Reads the sandbox when a path entry, at any moment, names the original project."""
    place = moved(entry)
    if place == entry:
        raise ImportError("not in the original project")
    for hook in sys.path_hooks:
        if hook is not _path_hook:
            try:
                return hook(place)
            except ImportError:
                continue
    # Not an ImportError: Python would go on and read the original folder.
    return _EmptyFolder


class _CopyFinder:
    """Asks the other finders in their order, and moves what they find to the sandbox."""

    @classmethod
    def find_spec(cls, name, path=None, target=None):
        for finder in list(sys.meta_path):
            find_spec = getattr(finder, "find_spec", None)
            if finder is cls or find_spec is None:
                continue
            spec = find_spec(name, path, target)
            if spec is None:
                continue
            place = moved(spec.origin) if spec.has_location else spec.origin
            if place == spec.origin:
                return spec
            if not os.path.exists(place):
                # Left out of the sandbox. Another finder may have a real second copy.
                continue
            folders = spec.submodule_search_locations
            return importlib.util.spec_from_file_location(
                name,
                place,
                submodule_search_locations=(
                    None if folders is None else [moved(folder) for folder in folders]
                ),
            )
        return None


def _is_audited(path):
    return path == _AUDITED or (
        os.path.basename(path) == os.path.basename(_AUDITED)
        and os.path.realpath(path) == _AUDITED_REAL
    )


def _compile_audited(source, path):
    """Compiles the source with switches so that tracebacks show the original lines."""
    with warnings.catch_warnings():
        # A mutant can look odd to the compiler. That is no message for the project, and
        # with warnings as errors it would stop the load.
        warnings.simplefilter("ignore")
        try:
            tree = ast.parse(source, path)
            for node in ast.walk(tree):
                if hasattr(node, "lineno"):
                    # Python 3.11 counts lines inside an f-string loosely, hence `min`.
                    line = _LINE_MAP[min(node.lineno, len(_LINE_MAP)) - 1]
                    node.lineno = node.end_lineno = line
                    # Columns in the changed text mean nothing in the original line.
                    node.col_offset = node.end_col_offset = 0
            return compile(tree, path, "exec", dont_inherit=True)
        except RecursionError:
            # Only very long expressions. Wrong line numbers are better than no audit.
            return compile(source, path, "exec", dont_inherit=True)


# Exists when a Python without this module would load the audited file from its original
# place. pytest looks it up, and the processes that tests start read it here.
_IMPORTABLE = os.path.join(_HERE, "chaos-original")


def original_is_importable():
    return os.path.exists(_IMPORTABLE)


def _finds_original():
    """Asks the finders as they are before `install` changes anything. Imports nothing."""
    names = os.path.splitext(os.path.relpath(_AUDITED, _COPY))[0].split(os.sep)
    for name in filter(str.isidentifier, names):
        for finder in list(sys.meta_path):
            try:
                spec = finder.find_spec(name, None, None)
            except Exception:
                continue
            if spec is None:
                continue
            places = list(spec.submodule_search_locations or ())
            if spec.has_location:
                places.append(spec.origin)
            for place in places:
                if moved(place) != place and _inside(_AUDITED, moved(place)):
                    return True
    return False


def install():
    """Starts the redirection. Called once, before the project's first import."""
    if "CHAOS_SESSION" in os.environ and _finds_original():
        with open(_IMPORTABLE, "w"):
            pass

    sys.path[:] = [moved(entry) for entry in sys.path]
    sys.path_hooks.insert(0, _path_hook)
    sys.path_importer_cache.clear()
    sys.meta_path.insert(0, _CopyFinder)

    # On the loader and not in a finder, so that it also holds for code that loads the
    # file by its path. The usual `get_code` would read and write a .pyc file.
    loader = importlib.machinery.SourceFileLoader
    usual_get_code = loader.get_code

    def get_code(self, fullname):
        if _is_audited(self.path):
            return _compile_audited(self.get_data(self.path), self.path)
        return usual_get_code(self, fullname)

    loader.get_code = get_code


def other_copies():
    """Paths of loaded modules that are the audited module, from another file."""
    found = []
    last = os.path.splitext(os.path.basename(_AUDITED))[0]
    if last == "__init__":
        last = os.path.basename(os.path.dirname(_AUDITED))
    for name, module in list(sys.modules.items()):
        # By name first. Every job does this, and looking into hundreds of modules takes
        # longer than a small test.
        if not name.endswith(last):
            continue
        path = getattr(module, "__file__", None)
        if isinstance(path, str) and os.path.basename(path) == os.path.basename(_AUDITED):
            path = os.path.abspath(path)
            if not _is_audited(path) and _is_copy(name, path):
                found.append(path)
    return found


def _is_copy(name, path):
    """Whether a module with this name and path could also be loaded from the audited file.

    `shop.cart` in site-packages/shop/cart.py is a copy of src/shop/cart.py: as many parts
    of both paths are equal as the name has.
    """
    count = len(name.split("."))
    if os.path.basename(path) == "__init__.py":
        count += 1
    parts = _AUDITED.split(os.sep)
    if path.split(os.sep)[-count:] != parts[-count:]:
        return False
    # The folder that would be on the path to import the audited file by this name.
    folder = os.sep.join(parts[:-count])
    if not _inside(folder, _COPY) or os.path.exists(os.path.join(folder, "__init__.py")):
        return False
    if count > 1:
        return True
    # A single name such as `utils` is easily something else, above all in the standard
    # library, so the folder must be one that is really used for imports.
    standard = os.path.dirname(os.path.abspath(os.__file__))
    if os.path.dirname(path) == standard:
        return False
    return folder in (_ROOT, os.path.join(_ROOT, "src")) or folder in sys.path
