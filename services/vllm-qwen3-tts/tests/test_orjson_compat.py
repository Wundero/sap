"""Tests for the local memory-safe orjson compatibility shim."""
import pytest

import orjson


def test_dumps_compact_utf8():
    assert orjson.dumps({"a": [1, "café"]}) == '{"a":[1,"café"]}'.encode()


def test_loads_accepts_bytes():
    assert orjson.loads(b'{"ok": true}') == {"ok": True}


@pytest.mark.parametrize("raw", [b"NaN", b"Infinity", b"-Infinity"])
def test_loads_rejects_non_standard_constants(raw):
    with pytest.raises(orjson.JSONDecodeError):
        orjson.loads(raw)


@pytest.mark.parametrize("raw", [b"\xef\xbb\xbf{}", "\ufeff{}"])
def test_loads_rejects_bom(raw):
    with pytest.raises(orjson.JSONDecodeError):
        orjson.loads(raw)


def test_fragment_is_embedded_as_raw_json():
    result = orjson.dumps({"body": orjson.Fragment(b'{"raw":1}')})
    assert result == b'{"body":{"raw":1}}'


def test_serializes_duck_typed_numpy_values_when_enabled():
    class FakeArray:
        def __init__(self, values):
            self.values = values

        def tolist(self):
            return self.values

    FakeArray.__module__ = "numpy"

    class FakeScalar:
        def item(self):
            return 2.5

    FakeScalar.__module__ = "numpy"

    result = orjson.dumps(
        {"arr": FakeArray([1, 2]), "scalar": FakeScalar()},
        option=orjson.OPT_SERIALIZE_NUMPY,
    )
    assert result == b'{"arr":[1,2],"scalar":2.5}'


def test_non_string_keys_require_option():
    with pytest.raises(TypeError):
        orjson.dumps({1: "one"})
    assert orjson.dumps({1: "one"}, option=orjson.OPT_NON_STR_KEYS) == b'{"1":"one"}'
