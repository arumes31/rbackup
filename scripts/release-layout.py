"""Preserve BuildKit's release index and expose its exact platform manifests."""
import hashlib
import json
from pathlib import Path
import re
import sys

INDEX = "application/vnd.oci.image.index.v1+json"
MANIFEST = "application/vnd.oci.image.manifest.v1+json"
ARCHES = {"amd64", "arm64"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def sha(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def blob(layout, digest):
    require(re.fullmatch(r"sha256:[0-9a-f]{64}", digest), "invalid digest")
    return layout / "blobs" / "sha256" / digest[7:]


def platform_descriptor(layout, descriptor):
    require(descriptor["mediaType"] == MANIFEST, "not an OCI image manifest")
    raw = blob(layout, descriptor["digest"]).read_bytes()
    require(sha(raw) == descriptor["digest"] and len(raw) == descriptor["size"], "manifest mismatch")
    config = json.loads(raw)["config"]
    raw = blob(layout, config["digest"]).read_bytes()
    require(sha(raw) == config["digest"] and len(raw) == config["size"], "config mismatch")
    return json.loads(raw)


def write_view(directory, descriptor):
    descriptor = dict(descriptor)
    descriptor["annotations"] = {"org.opencontainers.image.ref.name": "candidate"}
    (directory / "index.json").write_text(json.dumps({
        "schemaVersion": 2, "mediaType": INDEX, "manifests": [descriptor],
    }) + "\n")


def prepare(layout, metadata):
    digest = json.loads(metadata.read_text())["containerimage.digest"]
    path = blob(layout, digest)
    raw = path.read_bytes() if path.exists() else (layout / "index.json").read_bytes()
    require(sha(raw) == digest, "BuildKit index digest does not match local bytes")
    index = json.loads(raw)
    require(index.get("mediaType", INDEX) == INDEX and index["schemaVersion"] == 2, "not an OCI index")
    manifests = {}
    attestations = []
    for descriptor in index["manifests"]:
        platform = descriptor["platform"]
        os_name, arch = platform["os"], platform["architecture"]
        if os_name == arch == "unknown":
            annotations = descriptor.get("annotations", {})
            require(annotations.get("vnd.docker.reference.type") == "attestation-manifest",
                    "unexpected unknown platform")
            attestations.append(annotations.get("vnd.docker.reference.digest"))
            continue
        require(os_name == "linux" and arch in ARCHES and arch not in manifests, "unexpected or repeated platform")
        config = platform_descriptor(layout, descriptor)
        require((os_name, arch) == (config["os"], config["architecture"]), "image and index platform disagree")
        manifests[arch] = descriptor
    require(set(manifests) == ARCHES, "expected exactly linux/amd64 and linux/arm64")
    require(set(attestations) <= {d["digest"] for d in manifests.values()}, "attestation points outside candidate")
    path.parent.mkdir(parents=True, exist_ok=True)
    if not path.exists():
        path.write_bytes(raw)
    write_view(layout, {"mediaType": INDEX, "digest": digest, "size": len(raw)})
    for arch, descriptor in manifests.items():
        dest = layout.parent / arch
        dest.mkdir()
        (dest / "blobs").symlink_to("../" + layout.name + "/blobs", target_is_directory=True)
        (dest / "oci-layout").write_bytes((layout / "oci-layout").read_bytes())
        write_view(dest, descriptor)
    return digest


if __name__ == "__main__":
    print(prepare(Path(sys.argv[1]), Path(sys.argv[2])))
