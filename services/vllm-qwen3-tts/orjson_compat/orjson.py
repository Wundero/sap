"""Memory-safe subset of the orjson API used by vLLM.

shortcut: stdlib JSON covers the options vLLM uses (no datetime/UUID/Enum support); replace with upstream orjson once fixed.
"""
import json
import math

__version__ = "0.1.0"

OPT_SERIALIZE_NUMPY = 1 << 0
OPT_NON_STR_KEYS = 1 << 1

JSONDecodeError = json.JSONDecodeError


class Fragment:
    """Embed already-encoded JSON without re-encoding it."""

    __slots__ = ("value",)

    def __init__(self, value):
        if isinstance(value, str):
            value = value.encode("utf-8")
        if not isinstance(value, (bytes, bytearray)):
            raise TypeError("Fragment must be bytes or str")
        self.value = bytes(value)


def _reject_constant(value):
    raise JSONDecodeError(f"invalid JSON constant: {value}", value, 0)


def loads(data, *args, **kwargs):
    if isinstance(data, (bytes, bytearray)) and data.startswith(b"\xef\xbb\xbf"):
        raise JSONDecodeError("Unexpected UTF-8 BOM", "", 0)
    if isinstance(data, str) and data.startswith("\ufeff"):
        raise JSONDecodeError("Unexpected UTF-8 BOM", "", 0)
    kwargs.setdefault("parse_constant", _reject_constant)
    return json.loads(data, *args, **kwargs)


def _encode(value, option, default):
    if isinstance(value, Fragment):
        return value.value.decode("utf-8")
    if value is None:
        return "null"
    if isinstance(value, str):
        return json.dumps(value, ensure_ascii=False)
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, int):
        return json.dumps(value)
    if isinstance(value, float):
        return json.dumps(value) if math.isfinite(value) else "null"
    if isinstance(value, dict):
        parts = []
        for key, item in value.items():
            if isinstance(key, str):
                encoded_key = json.dumps(key, ensure_ascii=False)
            elif option & OPT_NON_STR_KEYS:
                if key is None:
                    encoded_key = '"null"'
                elif key is True:
                    encoded_key = '"true"'
                elif key is False:
                    encoded_key = '"false"'
                elif isinstance(key, (int, float)):
                    encoded_key = json.dumps(str(key))
                else:
                    raise TypeError(f"unsupported key type: {type(key).__name__}")
            else:
                raise TypeError(f"unsupported key type: {type(key).__name__}")
            parts.append(f"{encoded_key}:{_encode(item, option, default)}")
        return "{" + ",".join(parts) + "}"
    if isinstance(value, (list, tuple)):
        return "[" + ",".join(_encode(item, option, default) for item in value) + "]"
    if option & OPT_SERIALIZE_NUMPY:
        module = type(value).__module__
        if module == "numpy" or module.startswith("numpy."):
            if hasattr(value, "tolist"):
                return _encode(value.tolist(), option, default)
            if hasattr(value, "item"):
                return _encode(value.item(), option, default)
    if default is not None:
        replacement = default(value)
        if replacement is not value:
            return _encode(replacement, option, default)
    raise TypeError(f"Object of type {type(value).__name__} is not JSON serializable")


def dumps(value, default=None, option=0):
    return _encode(value, option, default).encode("utf-8")
