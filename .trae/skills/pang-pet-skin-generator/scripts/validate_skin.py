#!/usr/bin/env python3
"""Validate a Pang desktop pet skin package."""

from __future__ import annotations

import json
import struct
import sys
from pathlib import Path
from typing import Any


REACTIONS = {
    "idle",
    "walking",
    "waving",
    "listening",
    "thinking",
    "speaking",
    "happy",
    "sleepy",
    "success",
    "error",
}
REPEAT_VALUES = {"loop", "once", "reverse"}


def image_size(path: Path) -> tuple[int, int] | None:
    data = path.read_bytes()
    if data.startswith(b"\x89PNG\r\n\x1a\n") and len(data) >= 24:
        return struct.unpack(">II", data[16:24])
    if not (len(data) >= 30 and data[:4] == b"RIFF" and data[8:12] == b"WEBP"):
        return None

    kind = data[12:16]
    if kind == b"VP8X" and len(data) >= 30:
        width = 1 + int.from_bytes(data[24:27], "little")
        height = 1 + int.from_bytes(data[27:30], "little")
        return width, height
    if kind == b"VP8L" and len(data) >= 25 and data[20] == 0x2F:
        packed = int.from_bytes(data[21:25], "little")
        return 1 + (packed & 0x3FFF), 1 + ((packed >> 14) & 0x3FFF)
    if kind == b"VP8 ":
        marker = data.find(b"\x9d\x01\x2a", 20)
        if marker >= 0 and len(data) >= marker + 7:
            width, height = struct.unpack("<HH", data[marker + 3 : marker + 7])
            return width & 0x3FFF, height & 0x3FFF
    return None


def safe_asset(root: Path, value: Any, errors: list[str]) -> Path | None:
    if not isinstance(value, str) or not value:
        errors.append("Asset path must be a non-empty string")
        return None
    relative = Path(value)
    if relative.is_absolute() or ".." in relative.parts:
        errors.append(f"Unsafe asset path: {value}")
        return None
    candidate = (root / relative).resolve()
    try:
        candidate.relative_to(root.resolve())
    except ValueError:
        errors.append(f"Asset escapes skin directory: {value}")
        return None
    if not candidate.is_file():
        errors.append(f"Missing asset: {value}")
        return None
    return candidate


def positive_number(value: Any) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and value > 0


def validate_openpets(root: Path, manifest: dict[str, Any], errors: list[str]) -> None:
    version = manifest.get("spriteVersionNumber", 1)
    if version not in (1, 2):
        errors.append("OpenPets spriteVersionNumber must be 1 or 2")
        return

    sheet_name = manifest.get("spritesheetPath", "spritesheet.webp")
    sheet = safe_asset(root, sheet_name, errors)
    if sheet:
        size = image_size(sheet)
        expected = (1536, 1872 if version == 1 else 2288)
        if size is None:
            errors.append(f"Cannot decode image dimensions: {sheet_name}")
        elif size != expected:
            errors.append(
                f"OpenPets V{version} spritesheet must be "
                f"{expected[0]}x{expected[1]}, got {size[0]}x{size[1]}"
            )

    animations = manifest.get("animations")
    if animations is None:
        return
    if not isinstance(animations, dict):
        errors.append("OpenPets animations must be an object")
        return

    rows = 9 if version == 1 else 11
    for name, animation in animations.items():
        if not isinstance(animation, dict):
            errors.append(f"Animation {name} must be an object")
            continue
        row = animation.get("row")
        frames = animation.get("frames")
        fps = animation.get("fps")
        loop = animation.get("loop", True)
        if not isinstance(row, int) or isinstance(row, bool) or not 0 <= row < rows:
            errors.append(f"Animation {name} row must be in range 0..{rows - 1}")
        if not isinstance(frames, int) or isinstance(frames, bool) or not 1 <= frames <= 8:
            errors.append(f"Animation {name} frames must be in range 1..8")
        if not positive_number(fps):
            errors.append(f"Animation {name} fps must be positive")
        if not isinstance(loop, bool):
            errors.append(f"Animation {name} loop must be boolean")


def validate_image_set(root: Path, manifest: dict[str, Any], errors: list[str]) -> None:
    animations = manifest.get("animations")
    if not isinstance(animations, dict):
        errors.append("image-set animations must be an object")
        return

    missing = sorted(REACTIONS - animations.keys())
    if missing:
        errors.append(f"image-set is missing reactions: {', '.join(missing)}")
    for name, animation in animations.items():
        if not isinstance(animation, dict):
            errors.append(f"Animation {name} must be an object")
            continue
        safe_asset(root, animation.get("image"), errors)


def validate_native_sprite(root: Path, manifest: dict[str, Any], errors: list[str]) -> None:
    safe_asset(root, manifest.get("spritesheet", "sprites.webp"), errors)
    for field in ("frame_w", "frame_h", "frames_per_row"):
        value = manifest.get(field)
        if not isinstance(value, int) or isinstance(value, bool) or value <= 0:
            errors.append(f"{field} must be a positive integer")

    animations = manifest.get("animations")
    if not isinstance(animations, dict) or not animations:
        errors.append("Native sprite animations must be a non-empty object")
        return
    for name, animation in animations.items():
        if not isinstance(animation, dict):
            errors.append(f"Animation {name} must be an object")
            continue
        frames = animation.get("frames")
        if (
            not isinstance(frames, list)
            or not frames
            or any(not isinstance(frame, int) or isinstance(frame, bool) or frame < 0 for frame in frames)
        ):
            errors.append(f"Animation {name} frames must be non-negative integer indexes")
        if not positive_number(animation.get("fps")):
            errors.append(f"Animation {name} fps must be positive")
        if animation.get("repeat", "loop") not in REPEAT_VALUES:
            errors.append(f"Animation {name} repeat must be loop, once, or reverse")


def main() -> int:
    if len(sys.argv) != 2:
        print(f"Usage: {Path(sys.argv[0]).name} SKIN_DIRECTORY", file=sys.stderr)
        return 2

    root = Path(sys.argv[1]).expanduser().resolve()
    manifest_path = root / "pet.json"
    errors: list[str] = []
    if not manifest_path.is_file():
        print(f"ERROR: missing {manifest_path}", file=sys.stderr)
        return 1

    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        print(f"ERROR: cannot read pet.json: {exc}", file=sys.stderr)
        return 1
    if not isinstance(manifest, dict):
        print("ERROR: pet.json root must be an object", file=sys.stderr)
        return 1

    skin_id = manifest.get("id")
    if skin_id != root.name:
        errors.append(f"Manifest id must match directory name {root.name!r}")
    if not isinstance(skin_id, str) or not skin_id or any(
        not (char.isascii() and (char.isalnum() or char in "._-")) for char in skin_id
    ):
        errors.append("Skin id contains unsupported characters")

    is_openpets = any(
        key in manifest for key in ("displayName", "spritesheetPath", "spriteVersionNumber")
    )
    if is_openpets:
        validate_openpets(root, manifest, errors)
    elif manifest.get("type") == "image-set":
        validate_image_set(root, manifest, errors)
    elif manifest.get("type", "sprite") == "sprite":
        validate_native_sprite(root, manifest, errors)
    elif manifest.get("type") != "css":
        errors.append(f"Unsupported skin type: {manifest.get('type')!r}")

    if errors:
        for error in errors:
            print(f"ERROR: {error}", file=sys.stderr)
        return 1

    print(f"OK: {skin_id} ({'openpets' if is_openpets else manifest.get('type', 'sprite')})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
