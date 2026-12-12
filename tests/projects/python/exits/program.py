import os
import sys


def leave(code):
    if code > 0:
        os._exit(code)
    return code


def stop(code):
    if code > 0:
        sys.exit(code)
    return code
