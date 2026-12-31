"""Strata's tokenizer interface backed by a native Qwen tokenizer pack."""
from array import array
from collections.abc import Mapping, Sequence
import ctypes as C
from functools import lru_cache
import json
import math
import operator
import os
from pathlib import Path
import re
import struct
import sys
import threading
import weakref


class _Buffer(C.Structure):
    _fields_ = [("data", C.c_void_p), ("len", C.c_size_t)]


_BufferPtr = C.POINTER(_Buffer)
_U32Ptr = C.POINTER(C.c_uint32)
_I64Ptr = C.POINTER(C.c_int64)


@lru_cache(maxsize=1)
def _library(path):
    lib = C.CDLL(path)
    signatures = {
        "st_open": (C.c_void_p, C.c_char_p),
        "st_close": (None, C.c_void_p),
        "st_error": (C.c_char_p,),
        "st_len": (C.c_size_t, C.c_void_p),
        "st_lookup": (C.c_int64, C.c_void_p, C.c_char_p, C.c_size_t),
        "st_type": (C.c_int32, C.c_void_p, C.c_uint32),
        "st_text": (C.c_void_p, C.c_void_p, C.c_uint32, C.POINTER(C.c_size_t)),
        "st_specials": (_BufferPtr, C.c_void_p),
        "st_bytes": (_BufferPtr, C.c_void_p, C.c_uint32),
        "st_decode": (_BufferPtr, C.c_void_p, _U32Ptr, C.c_size_t),
        "st_encode": (_BufferPtr, C.c_void_p, C.c_char_p, C.c_size_t, C.c_bool,
                      _I64Ptr, C.c_size_t, C.c_bool),
        "st_free": (None, _BufferPtr),
    }
    for name, (result, *arguments) in signatures.items():
        function = getattr(lib, name)
        function.restype, function.argtypes = result, arguments
    return lib


def _native_error(lib):
    return (lib.st_error() or b"native tokenizer failed").decode("utf-8", "replace")


def _take(lib, result):
    if not result:
        raise ValueError(_native_error(lib))
    try:
        return C.string_at(result.contents.data, result.contents.len)
    finally:
        lib.st_free(result)


class _Vocabulary(Sequence):
    """A view into the pack. Only requested entries become Python objects."""

    def __init__(self, tokenizer, token_types=False):
        self.tokenizer = tokenizer
        self.token_types = token_types

    def __len__(self):
        return self.tokenizer.vocab_size

    def __getitem__(self, index):
        if isinstance(index, slice):
            return [self[i] for i in range(*index.indices(len(self)))]
        index = operator.index(index)
        if index < 0:
            index += len(self)
        if not 0 <= index < len(self):
            raise IndexError(index)
        tok = self.tokenizer
        if self.token_types:
            return tok._lib.st_type(tok._handle, index)
        size = C.c_size_t()
        ptr = tok._lib.st_text(tok._handle, index, C.byref(size))
        if not ptr:
            raise ValueError(_native_error(tok._lib))
        return C.string_at(ptr, size.value).decode("utf-8")


class _Ids(Mapping):
    def __init__(self, tokenizer):
        self.tokenizer = tokenizer

    def __len__(self):
        return self.tokenizer.vocab_size

    def __iter__(self):
        return iter(self.tokenizer.tokens)

    def __getitem__(self, literal):
        if not isinstance(literal, str):
            raise KeyError(literal)
        data = literal.encode("utf-8")
        tok = self.tokenizer
        found = tok._lib.st_lookup(tok._handle, data, len(data))
        if found < 0:
            raise KeyError(literal)
        return found


class NativeTokenizer:
    """The server's Python surface; the vocabulary and merges live only in Rust."""

    def __init__(self, directory, library_path=None):
        directory = Path(directory)
        config = json.loads((directory / "tokenizer.json").read_text(encoding="utf-8"))
        self.pre = config.get("pre") or "qwen35"
        self.special_ids = config.get("special_ids") or {}
        self.ignore_merges = config.get("ignore_merges") is True or self.pre == "qwen4"
        self._lib = _library(library_path or os.environ["STRATA_TOKENIZER_LIB"])
        self._handle = self._lib.st_open(os.fsencode(directory))
        if not self._handle:
            raise ValueError(_native_error(self._lib))
        weakref.finalize(self, self._lib.st_close, self._handle)
        self.vocab_size = self._lib.st_len(self._handle)
        special = _take(self._lib, self._lib.st_specials(self._handle))
        self.special_tokens = {self.tokens[i]: i for (i,) in struct.iter_unpack("<I", special)}
        self.control_tokens = [text for text, i in self.special_tokens.items() if self.token_types[i] == 3]
        self.max_special_len = max(map(len, self.special_tokens), default=1)

    @property
    def tokens(self):
        return _Vocabulary(self)

    @property
    def token_types(self):
        return _Vocabulary(self, token_types=True)

    @property
    def ids(self):
        return _Ids(self)

    def _iterator_spans(self, text, parse_special, plain):
        # Upstream's any() consumes one-shot iterators across successive matches.
        # Only this unusual case needs a Python scan; normal prompt spans are tuples.
        literals = [s for s in self.special_tokens if parse_special or s not in self.control_tokens]
        if not literals:
            return []
        pattern = "|".join(map(re.escape, sorted(literals, key=len, reverse=True)))
        return [(m.start(), m.start() + 1) for m in re.finditer(pattern, text)
                if any(a <= m.start() < b for a, b in plain)]

    def _encode(self, text, parse_special, plain, marked):
        if plain and not isinstance(plain, (list, tuple)):
            plain = self._iterator_spans(text, parse_special, plain)
        spans = None
        if plain:
            # Positions are code points. Clipping before the fixed-width FFI
            # conversion preserves Python's unbounded span coordinates.
            end = len(text)
            coordinates = (math.ceil(max(0, min(end, x))) for a, b in plain for x in (a, b))
            spans = (C.c_int64 * (2 * len(plain)))(*coordinates)
        data = text.encode("utf-8")
        result = self._lib.st_encode(self._handle, data, len(data), parse_special,
                                     spans, len(plain) if spans is not None else 0, marked)
        raw = _take(self._lib, result)
        count, = struct.unpack_from("<I", raw)
        end = 4 + 4 * count
        words = memoryview(raw)[4:end]
        if sys.byteorder == "little":
            ids = words.cast("I").tolist()
        else:
            ids = [i for (i,) in struct.iter_unpack("<I", words)]
        if marked:
            return ids, list(struct.iter_unpack("<II", memoryview(raw)[end:]))
        return ids

    def encode(self, text, parse_special=False, plain=()):
        return self._encode(text, parse_special, plain, False)

    def encode_marked(self, text, parse_special=False, plain=()):
        return self._encode(text, parse_special, plain, True)

    def token_bytes(self, i):
        i = operator.index(i)
        if not 0 <= i < self.vocab_size:
            raise IndexError(f"token id {i} is outside the vocabulary ({self.vocab_size})")
        return _take(self._lib, self._lib.st_bytes(self._handle, i))

    def decode(self, ids, errors="replace"):
        try:
            values = array("I", ids)
        except OverflowError as error:
            raise IndexError("token id is outside the vocabulary") from error
        data = (C.c_uint32 * len(values)).from_buffer(values)
        result = self._lib.st_decode(self._handle, data, len(values))
        if not result and any(i >= self.vocab_size for i in values):
            raise IndexError("token id is outside the vocabulary")
        return _take(self._lib, result).decode("utf-8", errors)


# Lazy startup builds the active Service in a worker while upstream's _main
# still holds its first tokenizer. Share unchanged packs without keeping old
# revisions alive after the last request or a failed switch.
_packs = weakref.WeakValueDictionary()
_pack_lock = threading.Lock()


def _load_upstream_tokenizer(directory):
    try:
        import strata_tokenizer as ST
    except ModuleNotFoundError:
        for env_name in ("STRATA_SOURCE", "STRATA_TEST_SOURCE"):
            src = os.environ.get(env_name)
            if src:
                tools = str(Path(src) / "tools")
                if tools not in sys.path:
                    sys.path.insert(0, tools)
        import strata_tokenizer as ST
    vocab = json.loads((directory / "vocab.json").read_text(encoding="utf-8"))
    tokens = [None] * len(vocab)
    for token, idx in vocab.items():
        tokens[idx] = token
    merges = [m for m in (directory / "merges.txt").read_text(encoding="utf-8").split("\n") if m]
    types = json.loads((directory / "token_type.json").read_text(encoding="utf-8"))
    tcfg = json.loads((directory / "tokenizer.json").read_text(encoding="utf-8"))
    return ST.Tokenizer(
        tokens, merges, types,
        tcfg.get("pre") or "qwen35",
        tcfg.get("special_ids") or None,
        normalizer=tcfg.get("normalizer"),
    )


def load_pack(directory):
    directory = Path(directory).resolve()
    with _pack_lock:
        revision = []
        for name in ("vocab.json", "merges.txt", "token_type.json", "tokenizer.json"):
            stat = (directory / name).stat()
            revision.append((stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns, stat.st_ctime_ns))
        key = directory, tuple(revision)
        tok = _packs.get(key)
        if tok is None:
            config = json.loads((directory / "tokenizer.json").read_text(encoding="utf-8"))
            if config.get("model") == "gpt2" and config.get("pre") in ("qwen35", "qwen4"):
                tok = NativeTokenizer(directory)
            else:
                tok = _load_upstream_tokenizer(directory)
            _packs[key] = tok
        return tok
