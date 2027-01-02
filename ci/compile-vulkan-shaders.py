#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
"""Assemble canonical Lawn GLES math into explicit Vulkan 1.1 shaders."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import struct
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent.parent
GLES = ROOT / "src/render/shaders"
OUT = ROOT / "src/render/vulkan_shaders"
OFFSETS = [
    ("int", "uClipCount", "", 0),
    ("int", "uOutputTransform", "", 4),
    ("float", "uContinuousCorners", "", 8),
    ("float", "uOutlineWidth", "", 12),
    ("vec4", "uViewportRect", "", 16),
    ("vec4", "uOutlineBounds", "", 32),
    ("vec2", "uOutlineRadius", "", 48),
    ("vec4", "uClips", "[16]", 64),
    ("vec2", "uClipRadii", "[16]", 320),
    ("vec4", "uColor", "", 576),
    ("float", "uAlpha", "", 592),
    ("float", "uSwizzle", "", 596),
    ("float", "uHasAlpha", "", 600),
]
CROSSFADE_OFFSETS = OFFSETS[:9] + [
    ("vec4", "uFromTransform", "", 576),
    ("vec4", "uToTransform", "", 592),
    ("vec4", "uFromBounds", "", 608),
    ("vec4", "uToBounds", "", 624),
    ("vec4", "uFlags", "", 640),
    ("float", "uBlend", "", 656),
    ("float", "uAlpha", "", 660),
]
BLUR_OFFSETS = [
    ("vec2", "uStep", "", 0),
    ("float", "uCenterWeight", "", 8),
    ("int", "uTapCount", "", 12),
    ("vec4", "uClamp", "", 16),
    ("vec2", "uTaps", "[15]", 32),
]
MASK_OFFSETS = OFFSETS[:9] + [
    ("vec4", "uSampleRect", "", 576),
    ("vec2", "uSize", "", 592),
    ("float", "uRadius", "", 600),
    ("float", "uOpacity", "", 604),
    ("vec4", "uClamp", "", 608),
    ("float", "uHasShape", "", 624),
    ("float", "uFillMode", "", 628),
    ("vec4", "uFillTint", "", 640),
    ("vec4", "uFillColor", "", 656),
    ("int", "uAuraCount", "", 672),
    ("float", "uAuraSpread", "", 676),
    ("vec4", "uAuraRects", "[24]", 688),
    ("vec2", "uAuraParams", "[24]", 1072),
]
GLASS_OFFSETS = OFFSETS[:9] + [
    ("vec4", "uSampleRect", "", 576),
    ("vec2", "uSampleLimit", "", 592),
    ("vec2", "uSize", "", 600),
    ("vec2", "uCoverage", "", 608),
    ("vec2", "uBackdropSize", "", 616),
    ("float", "uRadius", "", 624),
    ("float", "uBevel", "", 628),
    ("float", "uDepth", "", 632),
    ("float", "uEta", "", 636),
    ("float", "uProfile", "", 640),
    ("float", "uDisplacement", "", 644),
    ("float", "uChroma", "", 648),
    ("vec3", "uLight", "", 656),
    ("vec3", "uSpecular", "", 672),
    ("vec2", "uAmbient", "", 688),
    ("float", "uSaturation", "", 696),
    ("vec2", "uRim", "", 704),
    ("float", "uRimReflects", "", 712),
    ("float", "uOpacity", "", 716),
    ("vec4", "uTint", "", 720),
    ("vec4", "uLens", "", 736),
    ("float", "uHasShape", "", 752),
]
VERSION = "#version 450\n"


def uniform_block(name, offsets):
    return f"layout(std140, set=0, binding=0) uniform {name} {{\n" + "".join(
        f"    layout(offset={offset}) {kind} {member}{array};\n"
        for kind, member, array, offset in offsets
    ) + "};\n"


BLOCK = uniform_block("DrawUniforms", OFFSETS)
UNIFORM = re.compile(r"^uniform\s+(?:highp\s+)?(\w+)\s+(\w+)(\[\d+\])?;\s*$", re.M)


def read(name):
    return (GLES / name).read_text()


def remove_uniforms(source, expected):
    found = [(kind, name, array or "") for kind, name, array in UNIFORM.findall(source)]
    if sorted(found) != sorted(expected):
        raise ValueError(f"unexpected canonical uniform interface: {found} != {expected}")
    return UNIFORM.sub("", source)


def ordinary_branch(source):
    # The existing top-level conditional has two independent #ifdef sections:
    # one sampler declaration and one shade-path selection. Do not compile the
    # managed branch until the renderer owns its valid attachment/color policy.
    active = True
    output = []
    for line in source.splitlines(keepends=True):
        directive = line.strip()
        if directive == "#ifdef CUTEFISH_MANAGED_COLOR":
            if not active:
                raise ValueError("nested shader condition")
            active = False
        elif directive == "#else":
            active = not active
        elif directive == "#endif":
            active = True
        elif directive.startswith("#"):
            raise ValueError(f"unexpected shader preprocessor directive: {directive}")
        elif active:
            output.append(line)
    if not active:
        raise ValueError("unterminated shader conditional")
    return "".join(output)


def clip_math():
    source = remove_uniforms(read("rounded_clip.glsl"), [
        (kind, name, array) for kind, name, array, _ in OFFSETS[:9]
    ])
    old = "uViewportRect.y + uViewportRect.w - gl_FragCoord.y"
    new = "gl_FragCoord.y - uViewportRect.y"
    if source.count(old) != 1:
        raise ValueError("canonical framebuffer origin expression changed")
    return source.replace(old, new)


def vertex(textured):
    source = read("texture_vertex_shader.glsl" if textured else "color_vertex_shader.glsl")
    source = source.replace("attribute vec2 aPosition;", "layout(location=0) in vec2 aPosition;")
    if textured:
        source = source.replace("attribute vec2 aTexCoord;", "layout(location=1) in vec2 aTexCoord;")
        source = source.replace("varying vec2 vTexCoord;", "layout(location=0) out vec2 vTexCoord;")
    if re.search(r"\b(attribute|varying)\b", source):
        raise ValueError("canonical vertex interface changed")
    return VERSION + source


def fragment(textured):
    if textured:
        body = ordinary_branch(read("texture_fragment_shader.glsl"))
        body = remove_uniforms(body, [
            ("sampler2D", "uTexture", ""), ("float", "uAlpha", ""),
            ("float", "uSwizzle", ""), ("float", "uHasAlpha", ""),
        ])
        body = body.replace("varying vec2 vTexCoord;", "layout(location=0) in vec2 vTexCoord;")
        body = body.replace("texture2D(", "texture(")
        samplers = "layout(set=0, binding=1) uniform sampler2D uTexture;\n"
    else:
        body = remove_uniforms(read("color_fragment_shader.glsl"), [("vec4", "uColor", "")])
        samplers = ""
    source = VERSION + BLOCK + samplers + "layout(location=0) out vec4 fragmentColor;\n"
    source += clip_math() + body + read("clipped_main.glsl")
    source = source.replace("gl_FragColor", "fragmentColor")
    if re.search(r"\b(varying|attribute|texture2D|gl_FragColor)\b", source):
        raise ValueError("unconverted GLES keyword")
    return source


def crossfade_fragment():
    body = ordinary_branch(read("crossfade_fragment_shader.glsl"))
    body = remove_uniforms(body, [
        ("sampler2D", "uFromTexture", ""), ("sampler2D", "uToTexture", ""),
        *((kind, name, array) for kind, name, array, _ in CROSSFADE_OFFSETS[9:]),
    ])
    body = body.replace("varying vec2 vTexCoord;", "layout(location=0) in vec2 vTexCoord;")
    source = (
        VERSION + uniform_block("CrossfadeUniforms", CROSSFADE_OFFSETS)
        + "layout(set=0, binding=1) uniform sampler2D uFromTexture;\n"
        + "layout(set=0, binding=2) uniform sampler2D uToTexture;\n"
        + "layout(location=0) out vec4 fragmentColor;\n"
        + clip_math() + body + read("clipped_main.glsl")
    )
    return source.replace("texture2D(", "texture(").replace("gl_FragColor", "fragmentColor")


def blur_fragment():
    body = read("blur_fragment_shader.glsl")
    precision = read("clipped_precision.glsl")
    if not body.startswith(precision):
        raise ValueError("canonical blur precision adapter changed")
    body = remove_uniforms(body[len(precision):], [
        ("sampler2D", "uTexture", ""),
        *((kind, name, array) for kind, name, array, _ in BLUR_OFFSETS),
    ])
    body = body.replace("varying vec2 vTexCoord;", "layout(location=0) in vec2 vTexCoord;")
    # The shader receives image-native UV and clamp values. It is independent
    # of GLES framebuffer texture orientation because passes own those values.
    source = (
        VERSION + uniform_block("BlurUniforms", BLUR_OFFSETS)
        + "layout(set=0, binding=1) uniform sampler2D uTexture;\n"
        + "layout(location=0) out vec4 fragmentColor;\n" + body
    )
    return source.replace("texture2D(", "texture(").replace("gl_FragColor", "fragmentColor")


def backdrop_fragment(glass):
    source_name = "glass_fragment_shader.glsl" if glass else "blur_mask_fragment_shader.glsl"
    name, offsets = ("GlassUniforms", GLASS_OFFSETS) if glass else ("MaskUniforms", MASK_OFFSETS)
    body = remove_uniforms(read(source_name), [
        ("sampler2D", "uTexture", ""), ("sampler2D", "uShape", ""),
        *((kind, member, array) for kind, member, array, _ in offsets[9:]),
    ])
    body = body.replace("varying vec2 vTexCoord;", "layout(location=0) in vec2 vTexCoord;")
    # Canonical GLES samples a bottom-origin framebuffer capture. The Vulkan
    # image contract is top-left. Replace exactly that capture read, not the
    # independent shape UV or the lens/coverage math. Host uClamp (mask) is
    # already expressed in top-left captured image coordinates.
    old = "vec2(uv.x, 1.0 - uv.y)"
    if body.count(old) != 1:
        raise ValueError("canonical backdrop orientation expression changed")
    body = body.replace(old, "uv")
    source = (
        VERSION + uniform_block(name, offsets)
        + "layout(set=0, binding=1) uniform sampler2D uTexture;\n"
        + "layout(set=0, binding=2) uniform sampler2D uShape;\n"
        + "layout(location=0) out vec4 fragmentColor;\n"
        + clip_math() + body + read("clipped_main.glsl")
    )
    return source.replace("texture2D(", "texture(").replace("gl_FragColor", "fragmentColor")


def call(tool, *args):
    executable = os.environ.get(tool.upper().replace("-", "_"), tool)
    return subprocess.check_output([executable, *map(str, args)], text=True)


def verify(path, name):
    call("spirv-val", "--target-env", "vulkan1.1", path)
    asm = call("spirv-dis", path)
    execution = "Vertex" if name.endswith("_vert") else "Fragment"
    if not re.search(r'OpEntryPoint ' + execution + r' %\w+ "main"', asm):
        raise ValueError(f"{name}: unexpected entry point")
    if "OpCapability Shader" not in asm:
        raise ValueError(f"{name}: not a graphics shader")
    if name.endswith("_frag"):
        if name == "crossfade_frag":
            block_name, offsets = "CrossfadeUniforms", CROSSFADE_OFFSETS
            samplers = {"uFromTexture": 1, "uToTexture": 2}
        elif name == "blur_frag":
            block_name, offsets = "BlurUniforms", BLUR_OFFSETS
            samplers = {"uTexture": 1}
        elif name == "mask_frag":
            block_name, offsets = "MaskUniforms", MASK_OFFSETS
            samplers = {"uTexture": 1, "uShape": 2}
        elif name == "glass_frag":
            block_name, offsets = "GlassUniforms", GLASS_OFFSETS
            samplers = {"uTexture": 1, "uShape": 2}
        else:
            block_name, offsets = "DrawUniforms", OFFSETS
            samplers = {"uTexture": 1} if name.startswith("texture") else {}
        for index, (_, member, _, offset) in enumerate(offsets):
            assert re.search(rf'OpMemberName %{block_name} {index} "{member}"', asm), (name, member)
            assert re.search(rf'OpMemberDecorate %{block_name} {index} Offset {offset}\b', asm), (name, offset)
        block = re.search(rf"%{block_name} = OpTypeStruct (.+)", asm)
        assert block
        members = block.group(1).split()
        for index, (_, _, array, _) in enumerate(offsets):
            if array:
                array_type = re.escape(members[index])
                assert re.search(rf"OpDecorate {array_type} ArrayStride 16\b", asm)
                assert re.search(rf"{array_type} = OpTypeArray %\w+ %\w+", asm)
        assert re.search(r'OpDecorate %\w+ DescriptorSet 0\b', asm)
        assert re.search(r'OpDecorate %\w+ Binding 0\b', asm)
        assert 'OpDecorate %fragmentColor Location 0' in asm
        for sampler, binding in samplers.items():
            assert f"OpDecorate %{sampler} Binding {binding}" in asm
            assert f"OpDecorate %{sampler} DescriptorSet 0" in asm
        reflected_bindings = set(map(int, re.findall(r"OpDecorate %\w+ Binding (\d+)\b", asm)))
        assert reflected_bindings == {0, *samplers.values()}
        if samplers:
            assert "OpDecorate %vTexCoord Location 0" in asm
        assert re.search(r'OpExecutionMode %\w+ OriginUpperLeft', asm)
    else:
        assert "OpDecorate %aPosition Location 0" in asm
        if name.startswith("texture"):
            assert "OpDecorate %aTexCoord Location 1" in asm
            assert "OpDecorate %vTexCoord Location 0" in asm
    return asm


def text_array(data, source):
    if len(data) % 4:
        raise ValueError("unaligned SPIR-V")
    words = struct.unpack("<" + "I" * (len(data) // 4), data)
    assert words[0] == 0x07230203
    lines = ["// SPDX-License-Identifier: BSD-3-Clause",
             "// Generated by ci/compile-vulkan-shaders.py, do not edit.",
             "// GLSL SHA256: " + hashlib.sha256(source.encode()).hexdigest(), "["]
    for i in range(0, len(words), 8):
        lines.append("    " + ", ".join(f"0x{word:08x}" for word in words[i:i+8]) + ",")
    return "\n".join(lines + ["]", ""])


def decode_array(text):
    words = [int(word, 16) for word in re.findall(r"0x[0-9a-f]{8}", text)]
    return struct.pack("<" + "I" * len(words), *words)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--check", action="store_true")
    modes.add_argument("--validate-existing", action="store_true")
    args = parser.parse_args()
    shaders = {"color_vert": vertex(False), "color_frag": fragment(False),
               "texture_vert": vertex(True), "texture_frag": fragment(True),
               "crossfade_frag": crossfade_fragment(), "blur_frag": blur_fragment(),
               "mask_frag": backdrop_fragment(False), "glass_frag": backdrop_fragment(True)}
    with tempfile.TemporaryDirectory(prefix="lawn-vulkan-shaders-") as directory:
        tmp = Path(directory)
        for name, source in shaders.items():
            target = OUT / f"{name}.rs"
            spv = tmp / f"{name}.spv"
            if args.validate_existing:
                content = target.read_text()
                digest = hashlib.sha256(source.encode()).hexdigest()
                if f"// GLSL SHA256: {digest}" not in content:
                    raise ValueError(f"{name}: source hash changed")
                spv.write_bytes(decode_array(content))
            else:
                glsl = tmp / f"{name}.{name.rsplit('_', 1)[1]}"
                glsl.write_text(source)
                call("glslangValidator", "-V", "--target-env", "vulkan1.1", "-o", spv, glsl)
            verify(spv, name)
            result = text_array(spv.read_bytes(), source)
            if args.check or args.validate_existing:
                if target.read_text() != result:
                    raise ValueError(f"{name}: checked-in module differs")
            else:
                target.write_text(result)
            print(f"{name}: valid, reflected, {spv.stat().st_size} bytes, SHA256 {hashlib.sha256(spv.read_bytes()).hexdigest()}")


if __name__ == "__main__":
    main()
