"""Say in which parts of the screen two pictures differ (for the CI log)."""
import sys

from PIL import Image, ImageChops

actual = Image.open(sys.argv[1]).convert("RGB")
expected = Image.open(sys.argv[2]).convert("RGB")
print(f"actual size {actual.size}, expected {expected.size}")
if actual.size == expected.size:
    difference = ImageChops.difference(actual, expected).convert("L")
    print("changed area:", difference.point(lambda v: 255 if v > 24 else 0).getbbox())
    print("average difference in 12 x 5 parts of the screen (0 = same):")
    small = difference.resize((12, 5), Image.BOX)
    for y in range(5):
        print(" ".join(f"{small.getpixel((x, y)):4d}" for x in range(12)))
