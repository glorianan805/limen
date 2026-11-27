#!/usr/bin/env python3
"""Write Finder metadata on the mounted build image, without driving Finder."""
from pathlib import Path
import sys

from ds_store import DSStore
from mac_alias import Alias


def layout(volume):
    background = Alias.for_file(str(volume / ".background/install.png"))
    # Alias target/CNIDs are volume-relative. Do not ship our build mount path.
    background.volume.posix_path = b"/Volumes/Limen"
    with DSStore.open(str(volume / ".DS_Store"), "w+") as store:
        store["."]["vSrn"] = ("long", 1)
        store["."]["bwsp"] = {
            "ShowStatusBar": False, "ShowTabView": False, "ShowToolbar": False,
            "ShowPathbar": False, "ShowSidebar": False, "ContainerShowSidebar": False,
            "WindowBounds": "{{180, 140}, {720, 440}}", "SidebarWidth": 0,
        }
        store["."]["icvp"] = {
            "viewOptionsVersion": 1, "backgroundType": 2,
            "backgroundImageAlias": background.to_bytes(),
            "iconSize": 104.0, "textSize": 14.0, "gridSpacing": 100.0,
            "gridOffsetX": 0.0, "gridOffsetY": 0.0, "arrangeBy": "none",
            "labelOnBottom": True, "showItemInfo": False, "showIconPreview": False,
        }
        store["."]["vstl"] = ("type", b"icnv")
        store["Limen.app"]["Iloc"] = (182, 238)
        store["Applications"]["Iloc"] = (538, 238)


if __name__ == "__main__":
    layout(Path(sys.argv[1]))
