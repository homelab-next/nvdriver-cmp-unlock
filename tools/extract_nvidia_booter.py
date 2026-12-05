#!/usr/bin/env python3
"""Extract GA100 Booter IMAGE_PROD + SIG_PROD. Handles the three bindata source formats:
  - NvU8 byte-array (580.x)
  - NV_DECLARE_ALIGNED(NvU8, 8) byte-array (610.x)
  - NV_DECLARE_ALIGNED(NvU64, 8) u64-ULL (615.x)
"""
import pathlib, re, struct, sys, zlib

def parse(path):
    text = pathlib.Path(path).read_text()
    blocks = {}
    for m in re.finditer(
        r"// FUNCTION: \w+\(\"(?P<label>BINDATA_LABEL_\w+)\"\).*?"
        r"// COMPRESSION: (?P<comp>\w+).*?"
        r"// DATA SIZE \(bytes\): (?P<dsize>\d+).*?"
        r"// COMPRESSED SIZE \(bytes\): (?P<csize>\S+).*?"
        r"static BINDATA_CONST[^=]*= *\n\{(?P<body>[^}]*)\};",
        text, re.S):
        # Detect format by content
        if "ULL" in m["body"]:
            vals = [int(x, 16) for x in re.findall(r"0x([0-9a-fA-F]+)ULL", m["body"])]
            raw = b"".join(struct.pack("<Q", v) for v in vals)
            csize = int(m["csize"]) if m["csize"] != "N/A" else int(m["dsize"])
            raw = raw[:csize]
        else:
            raw = bytes(int(x, 16) for x in re.findall(r"0x([0-9a-fA-F]{2})", m["body"]))
        if m["comp"] == "YES":
            data = zlib.decompress(raw, -15)
        else:
            data = raw
        if len(data) != int(m["dsize"]):
            print(f"WARN {m['label']}: got {len(data)} want {m['dsize']}", file=sys.stderr)
        blocks[m["label"]] = data
    return blocks

if __name__ == "__main__":
    ref, out = sys.argv[1], sys.argv[2]
    outdir = pathlib.Path(out); outdir.mkdir(exist_ok=True)
    arch = parse(ref)
    name_map = {"BINDATA_LABEL_IMAGE_PROD":"image_prod",
                "BINDATA_LABEL_SIG_PROD":"sig_prod",
                "BINDATA_LABEL_IMAGE_DBG":"image_dbg",
                "BINDATA_LABEL_SIG_DBG":"sig_dbg"}
    for k, fn in name_map.items():
        if k in arch:
            (outdir / f"{fn}.bin").write_bytes(arch[k])
            print(f"wrote {fn}.bin = {len(arch[k])} bytes")
