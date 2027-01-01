#!/usr/bin/env python3
"""Checks for ARM image selection, CI coverage, chart placement, and docs."""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
INSTALLER = ROOT / "scripts" / "install-sherpa-onnx.sh"

X64_URL = (
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/"
    "sherpa-onnx-v2.0.4-linux-x64-shared-lib.tar.bz2"
)
X64_SHA256 = "aa6c181dc00285bb56ad0c9d7dcce77e536d44e265f96cb87da29cc8761ab242"
ARM64_URL = (
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/"
    "sherpa-onnx-v2.0.4-linux-aarch64-shared-cpu-lib.tar.bz2"
)
ARM64_SHA256 = "1d2aa0aa974438cca101bb7cbf54995bf305ac0f6992d058f2b3fe29b5c2008c"
CPU_IMAGES = ("sap-server", "onnx-whisper", "onnx-parakeet", "onnx-diarization")
CPU_MODEL_IMAGES = ("onnx-whisper", "onnx-parakeet", "onnx-diarization")
GPU_IMAGES = ("sap-server-gpu", "vllm-qwen3-tts", "torch-chatterbox")


def job_block(text, name):
    marker = f"\n  {name}:\n"
    if marker not in text:
        raise AssertionError(f"job {name} is missing")
    start = text.index(marker) + len(marker)
    match = re.search(r"\n  [A-Za-z0-9_-]+:\n", text[start:])
    end = start + match.start() if match else len(text)
    return text[start:end]


def run_installer(args, env=None):
    merged = os.environ.copy()
    merged.update(env or {})
    return subprocess.run(
        [str(INSTALLER), *args],
        capture_output=True,
        text=True,
        env=merged,
        check=False,
    )


class InstallerTests(unittest.TestCase):
    def test_print_maps_arch_aliases_to_release_assets(self):
        self.assertTrue(INSTALLER.exists(), "installer script is missing")
        cases = {
            "amd64": (X64_URL, X64_SHA256),
            "x86_64": (X64_URL, X64_SHA256),
            "arm64": (ARM64_URL, ARM64_SHA256),
            "aarch64": (ARM64_URL, ARM64_SHA256),
        }
        for arch, expected in cases.items():
            with self.subTest(arch=arch):
                result = run_installer(["--print"], {"SHERPA_ONNX_ARCH": arch})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip().splitlines(), list(expected))

    def test_rejects_unsupported_architecture(self):
        self.assertTrue(INSTALLER.exists(), "installer script is missing")
        result = run_installer(["--print"], {"SHERPA_ONNX_ARCH": "riscv64"})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unsupported architecture", result.stderr)

    def test_checksum_mismatch_fails_before_extracting(self):
        self.assertTrue(INSTALLER.exists(), "installer script is missing")
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            fake_curl = bin_dir / "curl"
            fake_curl.write_text(
                "#!/usr/bin/env bash\n"
                "set -euo pipefail\n"
                "out=''\n"
                "while [ $# -gt 0 ]; do\n"
                "  if [ \"$1\" = '-o' ]; then shift; out=\"$1\"; fi\n"
                "  shift\n"
                "done\n"
                "printf 'wrong bytes' > \"$out\"\n"
            )
            fake_curl.chmod(0o755)
            dest = root / "sherpa"
            result = run_installer(
                [str(dest)],
                {
                    "PATH": f"{bin_dir}:{os.environ['PATH']}",
                    "SHERPA_ONNX_ARCH": "amd64",
                },
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("FAILED", result.stdout + result.stderr)
            self.assertFalse(dest.exists())


class DockerfileTests(unittest.TestCase):
    def test_cpu_model_dockerfiles_use_shared_installer(self):
        for service in CPU_MODEL_IMAGES:
            with self.subTest(service=service):
                text = (ROOT / "services" / service / "Dockerfile").read_text()
                self.assertIn("ARG TARGETARCH", text)
                self.assertIn("install-sherpa-onnx.sh", text)
                self.assertNotIn("linux-x64-shared-lib.tar.bz2", text)
                self.assertNotIn("target-cpu=native", text)


class WorkflowTests(unittest.TestCase):
    def test_main_rust_tests_run_on_x86_and_arm(self):
        ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text()
        platform = job_block(ci, "platform")
        self.assertIn("matrix", platform)
        self.assertIn("ubuntu-latest", platform)
        self.assertIn("ubuntu-24.04-arm", platform)

    def test_server_image_builds_and_checks_health_on_both_arches(self):
        ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text()
        server = job_block(ci, "server-image")
        self.assertIn("matrix", server)
        self.assertIn("ubuntu-latest", server)
        self.assertIn("ubuntu-24.04-arm", server)
        self.assertIn("/health", server)
        self.assertIn("docker build -f services/sap/Dockerfile", server)

    def test_cpu_model_images_build_on_both_arches(self):
        workflows = (ROOT / ".github" / "workflows" / "model-services.yml").read_text()
        job = job_block(workflows, "cpu-images")
        self.assertIn("ubuntu-latest", job)
        self.assertIn("ubuntu-24.04-arm", job)
        self.assertIn("docker build", job)
        for service in CPU_MODEL_IMAGES:
            self.assertIn(service, job)

    def test_sap_cpu_changes_trigger_and_run_checks(self):
        ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text()
        platform = job_block(ci, "platform")
        self.assertIn("-p sap-cpu", platform)
        workflows = (ROOT / ".github" / "workflows" / "model-services.yml").read_text()
        for path in ("crates/sap-cpu/**", "scripts/install-sherpa-onnx.sh"):
            self.assertGreaterEqual(
                workflows.count(f'"{path}"'), 2, f"{path} missing from push/PR path filters"
            )
        onnx = job_block(workflows, "onnx-services")
        self.assertIn("-p sap-cpu", onnx)

    def test_image_workflow_publishes_multiarch_cpu_and_amd64_gpu(self):
        path = ROOT / ".github" / "workflows" / "images.yml"
        self.assertTrue(path.exists(), "images workflow is missing")
        workflow = path.read_text()
        self.assertIn("workflow_dispatch", workflow)
        self.assertIn("tags:", workflow)
        self.assertIn("packages: write", workflow)

        cpu = job_block(workflow, "cpu-images")
        self.assertIn("ubuntu-latest", cpu)
        self.assertIn("ubuntu-24.04-arm", cpu)
        self.assertIn("--platform", cpu)
        for image in CPU_IMAGES:
            self.assertIn(image, cpu)

        manifests = job_block(workflow, "cpu-manifests")
        self.assertIn("imagetools create", manifests)
        self.assertIn("$IMAGE_TAG-amd64", manifests)
        self.assertIn("$IMAGE_TAG-arm64", manifests)
        for image in CPU_IMAGES:
            self.assertIn(image, manifests)

        gpu = job_block(workflow, "gpu-images")
        self.assertIn("ubuntu-latest", gpu)
        self.assertNotIn("ubuntu-24.04-arm", gpu)
        self.assertNotIn("arm64", gpu)
        self.assertIn("linux/amd64", gpu)
        for image in GPU_IMAGES:
            self.assertIn(image, gpu)


class ChartAndDocsTests(unittest.TestCase):
    def test_chart_defaults_place_cpu_on_arm_and_gpu_on_x86(self):
        values = (ROOT / "charts" / "sap" / "values.yaml").read_text()
        self.assertIn("kubernetes.io/arch: arm64", values)
        self.assertIn("kubernetes.io/arch: amd64", values)
        migration = (
            ROOT / "charts" / "sap" / "templates" / "job-migrate.yaml"
        ).read_text()
        self.assertIn("nodeSelector", migration)
        models = (
            ROOT / "charts" / "sap" / "templates" / "deployment-models.yaml"
        ).read_text()
        self.assertIn('set $nodeSelector "kubernetes.io/arch" "amd64"', models)

    def test_architecture_table_lists_every_image(self):
        deployment = (ROOT / "docs" / "platform-deployment.md").read_text()
        lines = deployment.splitlines()
        for image in CPU_IMAGES:
            matches = [line for line in lines if f"`{image}`" in line and "|" in line]
            self.assertTrue(
                any("linux/amd64" in line and "linux/arm64" in line for line in matches),
                f"{image} is missing an amd64/arm64 table row",
            )
        for image in GPU_IMAGES:
            matches = [line for line in lines if f"`{image}`" in line and "|" in line]
            self.assertTrue(
                any("linux/amd64" in line and "linux/arm64" not in line for line in matches),
                f"{image} is missing an amd64-only table row",
            )

    def test_ecs_placement_uses_arm64_for_cpu_and_x86_64_for_gpu(self):
        path = ROOT / "docs" / "platform-ecs.md"
        self.assertTrue(path.exists(), "ECS placement guide is missing")
        text = path.read_text()
        self.assertIn("runtimePlatform", text)
        self.assertIn("ARM64", text)
        self.assertIn("X86_64", text)
        for image in CPU_IMAGES:
            self.assertIn(image, text)
        for image in GPU_IMAGES:
            self.assertIn(image, text)

    def test_kubernetes_docs_describe_cpu_and_gpu_arch_placement(self):
        kubernetes = (ROOT / "docs" / "platform-kubernetes.md").read_text()
        self.assertIn("kubernetes.io/arch: arm64", kubernetes)
        self.assertIn("kubernetes.io/arch: amd64", kubernetes)
        self.assertNotIn("Fargate", kubernetes)

    def test_releasing_docs_describe_image_publishing(self):
        releasing = (ROOT / "docs" / "releasing.md").read_text()
        self.assertIn("images.yml", releasing)
        self.assertIn("multi-arch", releasing.lower())


if __name__ == "__main__":
    unittest.main()
