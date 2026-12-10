#!/usr/bin/env python3
"""Detect private JVM methods that became virtual in Android dex."""

from __future__ import annotations

import argparse
import re
import struct
import sys
import zipfile
from pathlib import Path
from typing import Any


ULEB128_CONTINUATION_BIT = 128
ULEB128_PAYLOAD_MASK = 127
ULEB128_SHIFT_STEP = 7
ULEB128_MAX_BYTES = 5
ULEB128_FINAL_SHIFT = 28
ULEB128_FINAL_BYTE_MAX = 15

JVM_CLASS_MAGIC = 0xCAFEBABE
JVM_CLASS_VERSION_SIZE = 4
JVM_CONSTANT_UTF8 = 1
JVM_CONSTANT_CLASS = 7
JVM_CONSTANT_LONG = 5
JVM_CONSTANT_DOUBLE = 6
# Fixed payload size in bytes for each constant-pool tag (JVMS 4.4); UTF8 is length-prefixed.
JVM_CONSTANT_PAYLOAD_SIZES = {3: 4, 4: 4, 5: 8, 6: 8, 8: 2, 9: 4, 10: 4, 11: 4,
                              12: 4, 15: 3, 16: 2, 17: 4, 18: 4, 19: 2, 20: 2}
JVM_INTERFACE_INDEX_SIZE = 2
JVM_FIELD_HEADER_SIZE = 6
JVM_ACC_PRIVATE = 0x0002

DEX_HEADER_SIZE = 112
DEX_MAGIC_PATTERN = rb"dex\n0[0-9][0-9]\0"
DEX_FILE_SIZE_OFFSET = 32
DEX_ENDIAN_TAG = 0x12345678
DEX_NO_INDEX = 0xFFFFFFFF
DEX_STRING_IDS_OFFSET = 56
DEX_TYPE_IDS_OFFSET = 64
DEX_PROTO_IDS_OFFSET = 72
DEX_METHOD_IDS_OFFSET = 88
DEX_CLASS_DEFS_OFFSET = 96
DEX_STRING_ID_SIZE = 4
DEX_TYPE_ID_SIZE = 4
DEX_PROTO_ID_SIZE = 12
DEX_METHOD_ID_SIZE = 8
DEX_CLASS_DEF_SIZE = 32
DEX_TABLE_FORMATS = {
    DEX_STRING_ID_SIZE: "I",
    DEX_PROTO_ID_SIZE: "III",
    DEX_METHOD_ID_SIZE: "HHI",
    DEX_CLASS_DEF_SIZE: "IIIIIIII",
}


class MemberAccessError(ValueError):
    """An input cannot be safely checked."""


class Reader:
    def __init__(self, data: bytes, byte_order: str):
        self.data = data
        self.order = byte_order
        self.pos = 0

    def take(self, size: int) -> bytes:
        if size < 0 or self.pos + size > len(self.data):
            raise MemberAccessError("truncated data")
        result = self.data[self.pos:self.pos + size]
        self.pos += size
        return result

    def number(self, fmt: str) -> int:
        size = struct.calcsize(fmt)
        return struct.unpack(self.order + fmt, self.take(size))[0]

    def u1(self) -> int:
        return self.number("B")

    def u2(self) -> int:
        return self.number("H")

    def u4(self) -> int:
        return self.number("I")

    def uleb(self) -> int:
        result = 0
        for shift in range(0, ULEB128_MAX_BYTES * ULEB128_SHIFT_STEP, ULEB128_SHIFT_STEP):
            byte = self.u1()
            if shift == ULEB128_FINAL_SHIFT and byte > ULEB128_FINAL_BYTE_MAX:
                raise MemberAccessError("invalid uleb128")
            result |= (byte & ULEB128_PAYLOAD_MASK) << shift
            if not byte & ULEB128_CONTINUATION_BIT:
                return result
        raise MemberAccessError("invalid uleb128")

    def seek(self, pos: int) -> None:
        if pos < 0 or pos > len(self.data):
            raise MemberAccessError("offset outside data")
        self.pos = pos


def mutf8(data: bytes) -> str:
    # Modified UTF-8 encodes NUL as C0 80 and supplementary characters as surrogates.
    text = data.replace(b"\xc0\x80", b"\0").decode("utf-8", "surrogatepass")
    return text.encode("utf-16", "surrogatepass").decode("utf-16")


def parse_constant_pool(r: Reader, count: int) -> list[str | int | None]:
    pool: list[str | int | None] = [None] * count
    index = 1
    while index < count:
        tag = r.u1()
        if tag == JVM_CONSTANT_UTF8:
            pool[index] = mutf8(r.take(r.u2()))
        elif tag == JVM_CONSTANT_CLASS:
            pool[index] = r.u2()
        elif tag in JVM_CONSTANT_PAYLOAD_SIZES:
            r.take(JVM_CONSTANT_PAYLOAD_SIZES[tag])
            if tag in (JVM_CONSTANT_LONG, JVM_CONSTANT_DOUBLE):
                index += 1
                if index >= count:
                    raise MemberAccessError("invalid constant pool")
        else:
            raise MemberAccessError(f"unknown constant pool tag {tag}")
        index += 1
    return pool


def skip_attributes(r: Reader) -> None:
    for _ in range(r.u2()):
        r.u2()
        r.take(r.u4())


def skip_fields(r: Reader) -> None:
    for _ in range(r.u2()):
        r.take(JVM_FIELD_HEADER_SIZE)
        skip_attributes(r)


def parse_private_methods(r: Reader, pool: list[str | int | None]) -> set[tuple[str, str]]:
    private: set[tuple[str, str]] = set()
    for _ in range(r.u2()):
        flags, method_name, descriptor = r.u2(), r.u2(), r.u2()
        if not isinstance(pool[method_name], str) or not isinstance(pool[descriptor], str):
            raise MemberAccessError("invalid method name or descriptor")
        if flags & JVM_ACC_PRIVATE:
            private.add((pool[method_name], pool[descriptor]))
        skip_attributes(r)
    return private


def class_file(data: bytes, expected: str) -> set[tuple[str, str]]:
    r = Reader(data, ">")
    if r.u4() != JVM_CLASS_MAGIC:
        raise MemberAccessError("invalid class magic")
    r.take(JVM_CLASS_VERSION_SIZE)
    pool = parse_constant_pool(r, r.u2())
    r.u2()  # access_flags
    this_class = r.u2()
    super_class = r.u2()
    name = pool[pool[this_class]]
    if not isinstance(name, str) or name != expected:
        raise MemberAccessError(f"class name mismatch: expected {expected}, found {name}")
    if super_class:
        if not isinstance(pool[pool[super_class]], str):
            raise MemberAccessError("invalid superclass")
    r.take(r.u2() * JVM_INTERFACE_INDEX_SIZE)
    skip_fields(r)
    private = parse_private_methods(r, pool)
    skip_attributes(r)
    if r.pos != len(data):
        raise MemberAccessError("trailing class data")
    return private


def check_dex_header(data: bytes) -> None:
    if len(data) < DEX_HEADER_SIZE or not re.fullmatch(DEX_MAGIC_PATTERN, data[:8]):
        raise MemberAccessError("invalid or truncated dex header")


def read_table(r: Reader, offset: int, width: int) -> list[tuple[int, ...]]:
    r.seek(offset)
    size, start = r.u4(), r.u4()
    if size and (start < DEX_HEADER_SIZE or start + size * width > len(r.data)):
        raise MemberAccessError("dex table outside data")
    fmt = DEX_TABLE_FORMATS[width]
    return list(struct.iter_unpack("<" + fmt, r.data[start:start + size * width]))


def read_strings(r: Reader, string_ids: list[tuple[int, ...]]) -> list[str]:
    strings = []
    for (offset,) in string_ids:
        r.seek(offset)
        r.uleb()
        end = r.data.find(b"\0", r.pos)
        if end < 0:
            raise MemberAccessError("unterminated dex string")
        strings.append(mutf8(r.data[r.pos:end]))
    return strings


def read_protos(r: Reader, types: list[str], proto_ids: list[tuple[int, ...]]) -> list[str]:
    protos = []
    for _, return_type, params in proto_ids:
        parameters = []
        if params:
            r.seek(params)
            count = r.u4()
            parameters = [types[r.u2()] for _ in range(count)]
        protos.append("(" + "".join(parameters) + ")" + types[return_type])
    return protos


def parse_virtual_methods(r: Reader, class_data: int, descriptor: str,
                          methods: list[tuple[str, str, str]]) -> set[tuple[str, str]]:
    virtual: set[tuple[str, str]] = set()
    if not class_data:
        return virtual
    r.seek(class_data)
    static_fields, instance_fields, direct_methods, virtual_methods = (
        r.uleb(), r.uleb(), r.uleb(), r.uleb())
    for _ in range(static_fields + instance_fields):
        r.uleb()
        r.uleb()
    for count, is_virtual in ((direct_methods, False), (virtual_methods, True)):
        index = 0
        for _ in range(count):
            index += r.uleb()
            r.uleb()
            r.uleb()
            owner, method, proto = methods[index]
            if owner != descriptor:
                raise MemberAccessError("dex method belongs to another class")
            if is_virtual:
                virtual.add((method, proto))
    return virtual


def dex_file(data: bytes) -> dict[str, set[tuple[str, str]]]:
    r = Reader(data, "<")
    check_dex_header(data)
    r.seek(DEX_FILE_SIZE_OFFSET)
    if r.u4() != len(data) or r.u4() != DEX_HEADER_SIZE or r.u4() != DEX_ENDIAN_TAG:
        raise MemberAccessError("invalid dex size, header, or endian tag")
    string_ids = read_table(r, DEX_STRING_IDS_OFFSET, DEX_STRING_ID_SIZE)
    type_ids = read_table(r, DEX_TYPE_IDS_OFFSET, DEX_TYPE_ID_SIZE)
    proto_ids = read_table(r, DEX_PROTO_IDS_OFFSET, DEX_PROTO_ID_SIZE)
    method_ids = read_table(r, DEX_METHOD_IDS_OFFSET, DEX_METHOD_ID_SIZE)
    class_defs = read_table(r, DEX_CLASS_DEFS_OFFSET, DEX_CLASS_DEF_SIZE)
    strings = read_strings(r, string_ids)
    types = [strings[index] for (index,) in type_ids]
    protos = read_protos(r, types, proto_ids)
    methods = [(types[owner], strings[name], protos[proto])
               for owner, proto, name in method_ids]
    result: dict[str, set[tuple[str, str]]] = {}
    for cls, _, superclass, _, _, _, class_data, _ in class_defs:
        descriptor = types[cls]
        if not descriptor.startswith("L") or not descriptor.endswith(";"):
            raise MemberAccessError("invalid class descriptor")
        if superclass != DEX_NO_INDEX and superclass >= len(types):
            raise MemberAccessError("invalid superclass index")
        name = descriptor[1:-1]
        virtual = parse_virtual_methods(r, class_data, descriptor, methods)
        if name in result:
            raise MemberAccessError(f"duplicate dex class {name}")
        result[name] = virtual
    return result


def read_dex(paths: list[Path]) -> dict[str, set[tuple[str, str]]]:
    classes = {}
    for path in paths:
        if path.suffix.lower() == ".dex":
            entries = [(str(path), path.read_bytes())]
        else:
            with zipfile.ZipFile(path) as archive:
                names = [name for name in archive.namelist()
                         if re.fullmatch(r"(?:[^/]+/dex/)?classes(?:[0-9]+)?\.dex", name)]
                if not names:
                    raise MemberAccessError(f"{path}: archive contains no dex")
                entries = [(f"{path}!{name}", archive.read(name)) for name in names]
        for label, data in entries:
            try:
                parsed = dex_file(data)
            except (MemberAccessError, IndexError, UnicodeError, struct.error) as error:
                raise MemberAccessError(f"{label}: unparseable dex: {error}") from error
            if classes.keys() & parsed.keys():
                raise MemberAccessError(f"{label}: duplicate dex classes")
            classes.update(parsed)
    return classes


def input_classes(paths: list[Path], dex_names: set[str]) -> tuple[set[str], dict[str, Any]]:
    names = set()
    parsed: dict[str, Any] = {}

    def process(name: str, load) -> None:
        if not name.endswith(".class") or name.startswith("META-INF/versions/"):
            return
        name = name[:-6]
        if name == "module-info" or name.endswith("/module-info"):
            return
        if name in names:
            return
        names.add(name)
        if name in dex_names:
            try:
                parsed[name] = class_file(load(), name)
            except (MemberAccessError, IndexError, TypeError, UnicodeError, struct.error) as error:
                raise MemberAccessError(f"{name}.class: unparseable class: {error}") from error

    for path in paths:
        if path.is_dir():
            for file in path.rglob("*.class"):
                process(file.relative_to(path).as_posix(), file.read_bytes)
        else:
            with zipfile.ZipFile(path) as archive:
                for entry in archive.infolist():
                    process(entry.filename, lambda entry=entry: archive.read(entry))
    return names, parsed


KNOWN_ERRORS = (MemberAccessError, OSError, zipfile.BadZipFile, RuntimeError, EOFError)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--classes", action="append", required=True, type=Path, metavar="DIR|JAR",
                        help="input class directory or jar; first definition of a class wins")
    parser.add_argument("--require-class", action="append", default=[], metavar="BINARY.NAME",
                        help="require this class in both dex and input classes")
    parser.add_argument("artifacts", nargs="+", type=Path, metavar="APK|AAB|DEX")
    return parser.parse_args()


def check_coverage(dex: dict, names: set[str], required: list[str]) -> None:
    for required_class in required:
        name = required_class.replace(".", "/")
        if name not in dex:
            raise MemberAccessError(f"required class {required_class} missing from dex")
        if name not in names:
            raise MemberAccessError(f"required class {required_class} missing from inputs")
    if not set(dex) & names:
        raise MemberAccessError("zero matched classes; renamed or obfuscated output needs a mapping-aware check")


def find_violations(dex: dict, inputs: dict) -> list[str]:
    # inputs holds only classes present in both dex and the inputs.
    return [f"{name.replace('/', '.')}.{method}{descriptor}: private before R8, virtual after R8"
            for name in inputs
            for method, descriptor in inputs[name] & dex[name]]


def summary_line(dex: dict, names: set[str], inputs: dict, violations: int) -> str:
    matched = set(dex) & names
    return (f"member access: dex_classes={len(dex)} input_classes={len(names)} matched={len(matched)} "
            f"dex_only={len(set(dex) - names)} input_only={len(names - set(dex))} "
            f"private_methods_checked={sum(len(methods) for methods in inputs.values())} "
            f"violations={violations}")


def failure_reason(error: Exception) -> str:
    if isinstance(error, KNOWN_ERRORS):
        return str(error)
    return f"{type(error).__name__}: {error}"


def main() -> int:
    args = parse_args()
    dex: dict = {}
    names: set[str] = set()
    inputs: dict = {}
    violations: list[str] = []
    error: Exception | None = None
    try:
        dex = read_dex(args.artifacts)
        names, inputs = input_classes(args.classes, set(dex))
        check_coverage(dex, names, args.require_class)
        violations = sorted(find_violations(dex, inputs))
    except Exception as caught:
        error = caught
    for violation in violations:
        print(violation)
    print(summary_line(dex, names, inputs, len(violations)))
    if error is not None:
        print(f"member access verification failed: {failure_reason(error)}", file=sys.stderr)
    return 1 if error is not None or violations else 0


if __name__ == "__main__":
    raise SystemExit(main())
