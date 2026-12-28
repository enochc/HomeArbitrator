"""Generate the HomeVoice LLM launcher icon and the mic drawable as Android vector drawables and as an
SVG preview, from one set of shapes so the two never drift apart. The Arbitrator app has its own icon:
see scripts/make-app-icon.py.

Canvas is the adaptive-icon 108x108; launchers show the middle 72 and may
mask to a circle of radius 33, so everything important stays inside that.
"""
import os, sys

# Usage: python3 tools/make-icon.py evk/src/main/res/drawable
# Writes the vector drawables there, and icon-preview.svg (all masks plus the
# themed version) in the current folder to check by eye.
OUT = sys.argv[1]

BG_START, BG_MID, BG_END = "#2E1065", "#3730A3", "#0E7490"   # violet -> indigo -> teal
GLOW = "#FFFFFF"
MIC = "#FFFFFF"
WAVE = "#67E8F9"      # cyan
SPARK = "#FCD34D"     # amber

# Microphone capsule, cradle, stem and base
MIC_BODY = "M54,30 a9,9 0 0,1 9,9 v12 a9,9 0 0,1 -18,0 v-12 a9,9 0 0,1 9,-9z"
CRADLE = "M40,50 a14,14 0 0,0 28,0"
STEM = "M54,64 v7"
BASE = "M47,72 h14"
# Sound waves either side
WAVES = ["M71,41 q5,8.5 0,17", "M76.5,36 q9,13.5 0,27", "M37,41 q-5,8.5 0,17", "M31.5,36 q-9,13.5 0,27"]
WAVE_ALPHA = [1.0, 0.5, 1.0, 0.5]
# Four-point "AI" spark, upper right of the mic
SPARK_PATH = "M68.5,24 l1.7,4.8 4.8,1.7 -4.8,1.7 -1.7,4.8 -1.7,-4.8 -4.8,-1.7 4.8,-1.7z"


def strokes(color, mono=False):
    return [(CRADLE, color, 1.0, 3.6), (STEM, color, 1.0, 3.6), (BASE, color, 1.0, 3.6)] + [
        (p, color if mono else WAVE, a, 3.2) for p, a in zip(WAVES, WAVE_ALPHA)
    ]


def android_stroke(d, color, alpha, width):
    return (f'    <path android:pathData="{d}" android:strokeColor="{color}" android:strokeAlpha="{alpha}"\n'
            f'        android:strokeWidth="{width}" android:strokeLineCap="round" android:strokeLineJoin="round" />\n')


def android_fill(d, color, alpha=1.0):
    return f'    <path android:pathData="{d}" android:fillColor="{color}" android:fillAlpha="{alpha}" />\n'


HEAD = ('<?xml version="1.0" encoding="utf-8"?>\n'
        '<vector xmlns:android="http://schemas.android.com/apk/res/android"\n'
        '{extra}    android:width="108dp" android:height="108dp"\n'
        '    android:viewportWidth="108" android:viewportHeight="108">\n')


def write(name, body, extra=""):
    os.makedirs(OUT, exist_ok=True)
    with open(os.path.join(OUT, name), "w") as f:
        f.write(HEAD.format(extra=extra) + body + "</vector>\n")


# Background: diagonal gradient plus a soft glow behind the mic
bg = ('    <path android:pathData="M0,0h108v108h-108z">\n'
      '        <aapt:attr name="android:fillColor">\n'
      '            <gradient android:type="linear" android:startX="18" android:startY="18"\n'
      '                android:endX="90" android:endY="90"\n'
      f'                android:startColor="{BG_START}" android:centerColor="{BG_MID}" android:endColor="{BG_END}" />\n'
      '        </aapt:attr>\n'
      '    </path>\n'
      + android_fill("M54,52 m-30,0 a30,30 0 1,0 60,0 a30,30 0 1,0 -60,0", GLOW, 0.07)
      + android_fill("M54,52 m-20,0 a20,20 0 1,0 40,0 a20,20 0 1,0 -40,0", GLOW, 0.06))
write("ic_launcher_background.xml", bg, extra='    xmlns:aapt="http://schemas.android.com/aapt"\n')

fg = android_fill(MIC_BODY, MIC) + "".join(android_stroke(*s) for s in strokes(MIC)) + android_fill(SPARK_PATH, SPARK)
write("ic_launcher_foreground.xml", fg)

mono = android_fill(MIC_BODY, "#FFFFFF") + "".join(android_stroke(*s) for s in strokes("#FFFFFF", mono=True)) \
    + android_fill(SPARK_PATH, "#FFFFFF")
write("ic_launcher_monochrome.xml", mono)

# A plain white mic for the widget button and the listening card: the viewport
# is cropped to the mic so it fills the icon.
mic_only = android_fill(MIC_BODY, "#FFFFFF") + "".join(android_stroke(*s) for s in strokes("#FFFFFF", mono=True)[:3])
with open(os.path.join(OUT, "ic_mic.xml"), "w") as f:
    f.write('<?xml version="1.0" encoding="utf-8"?>\n'
            '<vector xmlns:android="http://schemas.android.com/apk/res/android"\n'
            '    android:width="24dp" android:height="24dp"\n'
            '    android:viewportWidth="46" android:viewportHeight="46">\n'
            '    <group android:translateX="-31" android:translateY="-28">\n'
            + mic_only + '    </group>\n</vector>\n')


# SVG preview: full square, circle mask, squircle mask, and monochrome
def svg_shapes(mono=False):
    s = f'<path d="{MIC_BODY}" fill="{MIC}"/>'
    for d, c, a, w in strokes(MIC, mono):
        s += f'<path d="{d}" stroke="{c}" stroke-opacity="{a}" stroke-width="{w}" fill="none" stroke-linecap="round"/>'
    s += f'<path d="{SPARK_PATH}" fill="{"#FFFFFF" if mono else SPARK}"/>'
    return s


def svg_icon(x, clip, mono=False):
    bgfill = "#1F2937" if mono else "url(#g)"
    glow = "" if mono else (f'<circle cx="54" cy="52" r="30" fill="#fff" fill-opacity="0.07"/>'
                            f'<circle cx="54" cy="52" r="20" fill="#fff" fill-opacity="0.06"/>')
    # Launchers show the middle 72 of 108: scale the 108 canvas so 72 fills 200px
    return (f'<g transform="translate({x},20)"><g clip-path="url(#{clip})">'
            f'<g transform="scale({200/72}) translate(-18,-18)">'
            f'<rect width="108" height="108" fill="{bgfill}"/>{glow}{svg_shapes(mono)}</g></g></g>')


svg = f'''<svg xmlns="http://www.w3.org/2000/svg" width="980" height="300" viewBox="0 0 980 300">
<defs>
<linearGradient id="g" gradientUnits="userSpaceOnUse" x1="18" y1="18" x2="90" y2="90">
<stop offset="0" stop-color="{BG_START}"/><stop offset="0.5" stop-color="{BG_MID}"/><stop offset="1" stop-color="{BG_END}"/></linearGradient>
<clipPath id="sq"><rect width="200" height="200" rx="0"/></clipPath>
<clipPath id="circle"><circle cx="100" cy="100" r="100"/></clipPath>
<clipPath id="squircle"><rect width="200" height="200" rx="58"/></clipPath>
</defs>
<rect width="980" height="300" fill="#F3F4F6"/>
{svg_icon(20, "sq")}{svg_icon(260, "circle")}{svg_icon(500, "squircle")}{svg_icon(740, "circle", mono=True)}
<g font-family="sans-serif" font-size="16" fill="#374151" text-anchor="middle">
<text x="120" y="250">full layer</text><text x="360" y="250">circle mask</text>
<text x="600" y="250">squircle mask</text><text x="840" y="250">themed (monochrome)</text></g>
</svg>'''
with open("icon-preview.svg", "w") as f:
    f.write(svg)
print("ok")
