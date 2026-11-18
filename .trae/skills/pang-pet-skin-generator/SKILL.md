---
name: pang-pet-skin-generator
description: Generate and validate Pang desktop pet skins in OpenPets, image-set, or native sprite formats. Use when the user asks to create, convert, repair, or package a Pang pet skin. Do not use for application UI themes.
---

# Pang Pet Skin Generator

Create a complete, usable skin package, not a mockup or manifest-only example.

## Inspect Before Generating

Read these current sources before choosing fields or animation semantics:

- `src-tauri/src/skin_manager.rs`
- `src/shared/rpc.ts`
- `src/core/skinEngine.ts`

Treat current code as authoritative if it differs from this Skill.

## Choose The Format

Use the smallest format that satisfies the request:

1. **OpenPets sprite** for a character with frame animation or when the user mentions OpenPets.
2. **Pang image-set** for separate reaction images without a sprite grid.
3. **Pang native sprite** only when custom frame sequences or a non-OpenPets grid are required.

Default new animated skins to OpenPets V1 unless the user requests V2 features.

## Package Location

Write generated user skins to:

```text
~/.pang-pet/pets/custom/<skin-id>/
├── pet.json
└── spritesheet.webp
```

Image-set skins may use `assets/` instead of `spritesheet.webp`.

Use a lowercase ASCII ID containing only letters, digits, dots, underscores, or hyphens. Ensure `pet.json.id` exactly matches the directory name. Do not overwrite an existing skin without explicit approval.

## OpenPets Rules

- V1 sprite size is exactly `1536x1872`.
- V2 sprite size is exactly `1536x2288`.
- Each frame is `192x208`.
- Each row has 8 cells.
- Use transparent backgrounds and keep character scale, anchor point, lighting, and style consistent across cells.
- Keep unused cells fully transparent.
- Do not add gutters, borders, labels, guides, or padding outside cell boundaries.

For V1, use this row layout:

| Row | Animation | Used frames |
| --- | --- | --- |
| 0 | idle | 6 |
| 1 | running-right | 8 |
| 2 | running-left | 8 |
| 3 | waving | 4 |
| 4 | jumping | 5 |
| 5 | failed | 8 |
| 6 | waiting | 6 |
| 7 | running | 6 |
| 8 | review | 6 |

Prefer a standard minimal manifest:

```json
{
  "id": "example-pet",
  "displayName": "Example Pet",
  "description": "Short description.",
  "spritesheetPath": "spritesheet.webp"
}
```

Add `"spriteVersionNumber": 2` for V2. Preserve valid source metadata when converting an existing OpenPets package.

Pang also accepts OpenPets source animation metadata in this form:

```json
{
  "idle": {
    "row": 0,
    "frames": 6,
    "fps": 6,
    "loop": true
  }
}
```

Do not replace OpenPets frame counts with Pang frame-index arrays inside the source package.

## Pang Image-Set Rules

Use `"type": "image-set"` and provide every expected reaction:

- `idle`
- `walking`
- `waving`
- `listening`
- `thinking`
- `speaking`
- `happy`
- `sleepy`
- `success`
- `error`

Each animation must contain an existing safe relative image path:

```json
{
  "idle": {
    "image": "assets/idle.png",
    "class": "image-breathe"
  }
}
```

Never use absolute paths, `..`, symlinks escaping the skin directory, or placeholder images.

## Pang Native Sprite Rules

Use `"type": "sprite"` with:

- `spritesheet`
- `frame_w`
- `frame_h`
- `frames_per_row`
- Pang reaction names

Each animation uses absolute frame indexes:

```json
{
  "frames": [0, 1, 2, 3],
  "fps": 8,
  "repeat": "loop"
}
```

Allowed repeat values are `loop`, `once`, and `reverse`.

## Asset Production

Generate real bitmap assets. Maintain a fixed character model sheet before producing animation frames. For each frame, verify:

- transparent alpha outside the character;
- no clipping at cell edges;
- feet or body anchor remains stable unless motion requires displacement;
- left/right motion is directionally correct;
- no text, watermark, checkerboard, or generation artifacts;
- all referenced files decode successfully.

When assembling a spritesheet, place frames at exact integer cell coordinates and export lossless WebP or PNG. Do not resize the final sheet after assembly.

## Validation

Run:

```bash
python3 .trae/skills/pang-pet-skin-generator/scripts/validate_skin.py \
  ~/.pang-pet/pets/custom/<skin-id>
```

Fix every reported error before presenting the skin.

For repository compatibility changes, also run the focused Rust tests with an isolated target directory:

```bash
~/.cargo/bin/cargo test \
  --manifest-path src-tauri/Cargo.toml \
  --target-dir /tmp/pang-pet-target \
  skin_manager
```

Start the desktop app from the repository root with:

```bash
npm run tauri dev
```

Do not use `cargo run` alone in development because it does not start the Vite server at port 1420.

Finally switch to the skin through Pang, verify idle and reaction animations visually, and check `~/.pang-pet/logs/` for skin parsing or asset errors.
