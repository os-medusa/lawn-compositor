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
VERSION = "#version 450\n"
BLOCK = "layout(std140, set=0, binding=0) uniform DrawUniforms {\n" + "".join(
    f"    layout(offset={offset}) {kind} {name}{array};\n"
    for kind, name, array, offset in OFFSETS
) + "};\n"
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
        for index, (_, member, _, offset) in enumerate(OFFSETS):
            assert re.search(rf'OpMemberName %DrawUniforms {index} "{member}"', asm), (name, member)
            assert re.search(rf'OpMemberDecorate %DrawUniforms {index} Offset {offset}\b', asm), (name, offset)
        # Each array member needs its own std140 array type and stride.
        block = re.search(r"%DrawUniforms = OpTypeStruct (.+)", asm)
        assert block
        members = block.group(1).split()
        for index in (7, 8):
            array_type = re.escape(members[index])
            assert re.search(rf"OpDecorate {array_type} ArrayStride 16\b", asm)
            assert re.search(rf"{array_type} = OpTypeArray %\w+ %\w+", asm)
        assert re.search(r'OpDecorate %\w+ DescriptorSet 0\b', asm)
        assert re.search(r'OpDecorate %\w+ Binding 0\b', asm)
        assert 'OpDecorate %fragmentColor Location 0' in asm
        if name.startswith("texture"):
            assert "OpDecorate %uTexture Binding 1" in asm
            assert "OpDecorate %uTexture DescriptorSet 0" in asm
            assert "OpDecorate %vTexCoord Location 0" in asm
        else:
            assert " Binding 1" not in asm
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
               "texture_vert": vertex(True), "texture_frag": fragment(True)}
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
