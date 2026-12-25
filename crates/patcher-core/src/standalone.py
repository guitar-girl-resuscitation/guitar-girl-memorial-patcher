"""Remove mandatory split declarations before apktool rebuilds the base."""
import sys
import xml.etree.ElementTree as ET

ANDROID = "http://schemas.android.com/apk/res/android"
ET.register_namespace("android", ANDROID)
A = "{" + ANDROID + "}"
tree = ET.parse(sys.argv[1])
root = tree.getroot()
app = root.find("application")
if app is None or root.get("split") or root.find("uses-split") is not None:
    raise ValueError("standalone build requires a base without feature dependencies")
for node in (root, app):
    for key in ("isSplitRequired", "requiredSplitTypes", "splitTypes"):
        node.attrib.pop(A + key, None)
for meta in app.findall("meta-data"):
    if meta.get(A + "name") in {"com.android.vending.splits.required", "com.android.vending.splits",
                                "com.android.dynamic.apk.fused.modules", "com.android.vending.derived.apk.id"}:
        app.remove(meta)
if sys.argv[2:] == ["discord"]:
    queries = root.find("queries")
    if queries is None:
        queries = ET.SubElement(root, "queries")
    ET.SubElement(queries, "package", {A + "name": "com.discord"})
    ET.SubElement(ET.SubElement(queries, "intent"), "action",
                  {A + "name": "com.discord.socialsdk.rpc.IDiscordRpcService"})
tree.write(sys.argv[1], encoding="utf-8", xml_declaration=True)
