// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::refs::{RefRepoConfig, RefRepoRegistry};
use crate::repo::RepoContext;
use crate::sandbox::SandboxConfig;
use std::collections::BTreeMap;

#[test]
fn build_qemu_args_handles_kvm_tcg_restrict_and_virtiofs() {
    let mounts = [
        ("work", Path::new("/tmp/vfs-work.sock")),
        ("ref-0", Path::new("/tmp/vfs-ref0.sock")),
    ];
    let args = build_qemu_args(&QemuLaunchSpec {
        arch: QemuArch::Amd64,
        firmware: None,
        disk_path: Path::new("/tmp/disk.qcow2"),
        seed_iso_path: Path::new("/tmp/seed.iso"),
        console_log_path: Path::new("/tmp/console.log"),
        ssh_port: 22222,
        memory_mb: 4096,
        cpus: 4,
        accel: QemuAccel::Tcg,
        restrict_net: true,
        share_devices: QemuShareDevices::VirtioFs(&mounts),
    });

    assert!(args.iter().any(|a| a.contains("accel=tcg")));
    assert!(args.windows(2).any(|w| w == ["-cpu", "max"]));
    assert!(args.windows(2).any(|w| w == ["-m", "4096"]));
    assert!(args.windows(2).any(|w| w == ["-smp", "4"]));
    assert!(args.contains(&"file:/tmp/console.log".to_string()));
    assert!(
        args.iter()
            .any(|a| a == "user,id=net0,restrict=on,hostfwd=tcp:127.0.0.1:22222-:22")
    );
    assert!(args.contains(&"memory-backend-memfd,id=mem,size=4096M,share=on".to_string()));
    assert!(args.contains(&"vhost-user-fs-pci,chardev=vfs0,tag=work".to_string()));
    assert!(args.contains(&"vhost-user-fs-pci,chardev=vfs1,tag=ref-0".to_string()));
}

#[test]
fn build_virtiofsd_args_adds_readonly_when_requested() {
    let ro = build_virtiofsd_args(Path::new("/tmp/s.sock"), Path::new("/refs/linux"), true);
    assert!(ro.windows(2).any(|w| w == ["--sandbox", "namespace"]));
    assert!(ro.windows(2).any(|w| w == ["--seccomp", "kill"]));
    assert!(ro.contains(&"--readonly".to_string()));

    let rw = build_virtiofsd_args(Path::new("/tmp/s.sock"), Path::new("/repo"), false);
    assert!(!rw.contains(&"--readonly".to_string()));
}

#[test]
fn render_cloud_init_user_data_provisions_root_and_user_keys_and_mounts() {
    let mounts = vec![
        QemuHostMount {
            tag: "work".into(),
            host_path: PathBuf::from("/src/app"),
            guest_path: "/work".into(),
            read_only: false,
        },
        QemuHostMount {
            tag: "ref-0".into(),
            host_path: PathBuf::from("/src/linux"),
            guest_path: "/refs/linux".into(),
            read_only: true,
        },
    ];

    let user_data = render_cloud_init_user_data(&CloudInitSpec {
        guest_os: QemuGuestOs::Linux,
        share_backend: QemuShareBackend::VirtioFs,
        ssh_user: "devacp",
        keys: &CloudInitSshKeys {
            client_pubkey: "ssh-ed25519 AAAA client",
            root_pubkey: "ssh-ed25519 CCCC root",
            host_privkey_pem: "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----\n",
            host_pubkey: "ssh-ed25519 BBBB host",
        },
        mounts: &mounts,
        git_overlay: None,
    });
    assert!(user_data.contains("disable_root: false"));
    assert!(user_data.contains("- name: 'root'"));
    assert!(user_data.contains("'ssh-ed25519 CCCC root'"));
    assert!(user_data.contains("- name: 'devacp'"));
    assert!(user_data.contains("'ssh-ed25519 AAAA client'"));
    assert!(user_data.contains("sudo: false"));
    assert!(!user_data.contains("NOPASSWD"));
    assert!(user_data.contains("ssh_pwauth: false"));
    assert!(user_data.contains("PermitRootLogin prohibit-password"));
    assert!(user_data.contains(ROOT_SSHD_DROPIN_PATH));
    assert!(user_data.contains("systemctl reload ssh"));
    assert!(user_data.contains("growpart:"));
    assert!(user_data.contains("resize_rootfs: true"));
    assert!(user_data.contains("'rw,nofail'"));
    assert!(user_data.contains("'ro,nofail'"));
    assert!(user_data.contains("[ mkdir, -p, '/refs/linux' ]"));
}

#[test]
fn prepared_qcow2_path_changes_on_fingerprint_shell_and_commands() {
    let sh = SandboxShell::default_posix();
    let bash = SandboxShell::parse_str("/bin/bash -ec").unwrap();
    let cmds = vec![PrepareStep::new(
        SandboxExecUser::Root,
        "apt-get update && apt-get install -y gcc",
    )];

    let p1 = prepared_qcow2_path("fp1", &sh, &cmds);
    let p2 = prepared_qcow2_path("fp1", &sh, &cmds);
    assert_eq!(p1, p2);
    assert_ne!(p1, prepared_qcow2_path("fp2", &sh, &cmds));
    assert_ne!(p1, prepared_qcow2_path("fp1", &bash, &cmds));
    assert_ne!(
        p1,
        prepared_qcow2_path(
            "fp1",
            &sh,
            &[PrepareStep::new(SandboxExecUser::Root, "true")]
        )
    );
    assert_ne!(
        p1,
        prepared_qcow2_path(
            "fp1",
            &sh,
            &[PrepareStep::new(
                SandboxExecUser::User,
                "apt-get update && apt-get install -y gcc",
            )]
        )
    );
}

#[tokio::test]
async fn ensure_base_image_checks_auto_pull_and_optional_sha256() {
    let tmp = tempfile::tempdir().unwrap();
    let missing_img = tmp.path().join("missing.qcow2");

    let no_pull = SandboxConfig {
        driver: crate::sandbox::SandboxDriverKind::Qemu,
        image: Some(missing_img.to_string_lossy().into_owned()),
        image_url: Some("https://example.com/test.qcow2".into()),
        auto_pull: false,
        ..Default::default()
    };
    let err = ensure_base_image(&no_pull).await.unwrap_err();
    assert!(err.to_string().contains("auto_pull = false"));

    // Existing image passes when sha256 omitted or matches, fails on mismatch.
    let real_img = tmp.path().join("ubuntu.qcow2");
    std::fs::write(&real_img, b"fake-qcow2-payload").unwrap();
    let ok_no_sha = SandboxConfig {
        driver: crate::sandbox::SandboxDriverKind::Qemu,
        image: Some(real_img.to_string_lossy().into_owned()),
        ..Default::default()
    };
    assert_eq!(ensure_base_image(&ok_no_sha).await.unwrap(), real_img);

    let actual_sha = sha256_file_hex(&real_img).unwrap();
    let ok_with_sha = SandboxConfig {
        image_sha256: Some(actual_sha),
        ..ok_no_sha.clone()
    };
    assert_eq!(ensure_base_image(&ok_with_sha).await.unwrap(), real_img);

    let bad_sha = SandboxConfig {
        image_sha256: Some("0".repeat(64)),
        ..ok_no_sha
    };
    let err = ensure_base_image(&bad_sha).await.unwrap_err();
    assert!(err.to_string().contains("SHA-256 mismatch"));
}

#[test]
fn collect_virtiofs_mounts_respects_ro_refs_and_build_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    let build_dir = tmp.path().join("build");
    let ref_a = tmp.path().join("linux");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::create_dir_all(&build_dir).unwrap();
    std::fs::create_dir_all(&ref_a).unwrap();

    let repo = RepoContext::discover(Some(&repo_dir)).unwrap();
    let mut ref_cfgs = BTreeMap::new();
    ref_cfgs.insert(
        "linux".into(),
        RefRepoConfig {
            path: ref_a,
            description: None,
            mount_in_sandbox: true,
        },
    );
    let refs = RefRepoRegistry::build(&ref_cfgs, &[]).unwrap();
    let cfg = SandboxConfig {
        driver: crate::sandbox::SandboxDriverKind::Qemu,
        image: Some("/tmp/vm.qcow2".into()),
        mount: SandboxMountMode::Ro,
        build_dir: Some(build_dir),
        ..Default::default()
    };

    let plan = collect_qemu_mounts(&cfg, &repo, &refs, None).unwrap();
    let mounts = plan.mounts;
    assert_eq!(plan.git_overlay, None);
    assert_eq!(mounts.len(), 3);
    assert_eq!(mounts[0].tag, "work");
    assert!(mounts[0].read_only);
    assert_eq!(mounts[1].tag, "build");
    assert!(!mounts[1].read_only);
    assert_eq!(mounts[2].guest_path, "/refs/linux");
    assert!(mounts[2].read_only);
}

#[test]
fn collect_qemu_mounts_adds_skills_dir_readonly() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    let skills_dir = tmp.path().join("skills");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::create_dir_all(&skills_dir).unwrap();
    let repo = RepoContext::discover(Some(&repo_dir)).unwrap();
    let cfg = SandboxConfig {
        driver: crate::sandbox::SandboxDriverKind::Qemu,
        image: Some("/tmp/img.qcow2".into()),
        ..Default::default()
    };

    let plan =
        collect_qemu_mounts(&cfg, &repo, &RefRepoRegistry::default(), Some(&skills_dir)).unwrap();
    let mounts = plan.mounts;
    assert_eq!(plan.git_overlay, None);
    assert_eq!(mounts.len(), 2);
    assert_eq!(mounts[1].tag, "skills");
    assert_eq!(mounts[1].host_path, skills_dir);
    assert_eq!(mounts[1].guest_path, "/skills");
    assert!(mounts[1].read_only);
}

#[test]
fn discovers_virtiofsd_from_vhost_user_descriptors() {
    let tmp = tempfile::tempdir().unwrap();
    let etc_dir = tmp.path().join("etc-vhost");
    let usr_dir = tmp.path().join("usr-vhost");
    std::fs::create_dir_all(&etc_dir).unwrap();
    std::fs::create_dir_all(&usr_dir).unwrap();

    let bin_etc = tmp.path().join("virtiofsd-etc");
    let bin_usr = tmp.path().join("virtiofsd-usr");
    std::fs::write(&bin_etc, b"#!/bin/sh\n").unwrap();
    std::fs::write(&bin_usr, b"#!/bin/sh\n").unwrap();

    std::fs::write(
        usr_dir.join("10-gpu.json"),
        format!(r#"{{"type":"gpu","binary":"{}"}}"#, bin_usr.display()),
    )
    .unwrap();
    std::fs::write(
        usr_dir.join("20-missing.json"),
        r#"{"type":"fs","binary":"/nonexistent/virtiofsd"}"#,
    )
    .unwrap();
    std::fs::write(
        usr_dir.join("30-relative.json"),
        r#"{"type":"fs","binary":"virtiofsd"}"#,
    )
    .unwrap();
    std::fs::write(
        usr_dir.join("50-virtiofsd.json"),
        format!(r#"{{"type":"fs","binary":"{}"}}"#, bin_usr.display()),
    )
    .unwrap();

    let found = discover_virtiofsd_from_vhost_user_dirs(&[&etc_dir, &usr_dir]);
    assert_eq!(found.as_deref(), Some(bin_usr.as_path()));

    // Higher-precedence directory overrides usr_dir.
    std::fs::write(
        etc_dir.join("50-virtiofsd.json"),
        format!(r#"{{"type":"fs","binary":"{}"}}"#, bin_etc.display()),
    )
    .unwrap();
    let overridden = discover_virtiofsd_from_vhost_user_dirs(&[&etc_dir, &usr_dir]);
    assert_eq!(overridden.as_deref(), Some(bin_etc.as_path()));

    assert_eq!(
        resolve_virtiofsd_bin(Some(Path::new("/custom/virtiofsd"))),
        PathBuf::from("/custom/virtiofsd")
    );
}

#[test]
fn qcow2_overlay_args_grow_only_when_larger_than_backing() {
    let parsed = parse_qemu_img_info(r#"{"virtual-size": 2361393152, "format": "qcow2"}"#).unwrap();
    assert_eq!(parsed.virtual_size, 2_361_393_152);
    assert_eq!(parsed.format, "qcow2");
    assert!(parse_qemu_img_info(r#"{"format": "qcow2"}"#).is_err());

    let small_args = build_qcow2_overlay_args(
        Path::new("/base.qcow2"),
        Path::new("/overlay.qcow2"),
        parsed.virtual_size,
        &parsed.format,
        20,
    );
    assert_eq!(small_args.last().map(String::as_str), Some("20G"));

    let large_backing = 50u64 * 1024 * 1024 * 1024;
    let large_args = build_qcow2_overlay_args(
        Path::new("/big.qcow2"),
        Path::new("/overlay.qcow2"),
        large_backing,
        "qcow2",
        20,
    );
    assert_eq!(
        large_args.last().map(String::as_str),
        Some("/overlay.qcow2")
    );

    let raw_info = parse_qemu_img_info(r#"{"virtual-size": 1024, "format": "raw"}"#).unwrap();
    assert_eq!(raw_info.format, "raw");
    let raw_args = build_qcow2_overlay_args(
        Path::new("/base.raw"),
        Path::new("/overlay.qcow2"),
        raw_info.virtual_size,
        &raw_info.format,
        2,
    );
    assert!(raw_args.windows(2).any(|w| w == ["-F", "raw"]));
    assert!(parse_qemu_img_info(r#"{"virtual-size": 1024, "format": "-bad"}"#).is_err());
    assert!(parse_qemu_img_info(r#"{"virtual-size": 1024, "format": "qcow2 bad"}"#).is_err());
}

#[test]
fn prepare_cleanup_runs_directly_as_root_without_sudo() {
    let argv = build_prepare_cleanup_argv(QemuGuestOs::Linux);
    assert_eq!(argv[0], "/bin/sh");
    assert_eq!(argv[1], "-c");
    let script = &argv[2];
    assert!(script.contains("rm -f /root/.ssh/authorized_keys"));
    assert!(!script.contains(ROOT_SSHD_DROPIN_PATH));
    assert!(script.contains("cloud-init clean"));
    assert!(script.contains("sync"));
    assert!(script.contains("poweroff"));
    assert!(!script.contains("sudo"));

    let bsd_argv = build_prepare_cleanup_argv(QemuGuestOs::FreeBsd);
    assert_eq!(bsd_argv[0], "/bin/sh");
    assert_eq!(bsd_argv[1], "-c");
    let bsd_script = &bsd_argv[2];
    assert!(bsd_script.contains("rm -rf /var/cache/nuageinit"));
    assert!(bsd_script.contains("rm -f /root/.ssh/authorized_keys"));
    assert!(bsd_script.contains("touch /firstboot"));
    assert!(bsd_script.contains("shutdown -p now"));
    assert!(!bsd_script.contains("cloud-init"));
    assert!(!bsd_script.contains("sudo"));
}

#[test]
fn ephemeral_disk_path_lives_under_qemu_runs_cache_dir() {
    let run_id = Uuid::nil();
    let runs_dir = qemu_runs_dir();
    if std::env::var_os("XDG_CACHE_HOME").is_some() || std::env::var_os("HOME").is_some() {
        assert!(runs_dir.ends_with(Path::new("devacp").join("qemu").join("runs")));
    }

    let path = ephemeral_disk_path("ubuntu-vm", run_id);
    assert_eq!(path.parent(), Some(runs_dir.as_path()));
    assert_eq!(
        path.file_name().and_then(|s| s.to_str()),
        Some("ubuntu-vm-00000000-0000-0000-0000-000000000000.qcow2")
    );

    let sanitized = ephemeral_disk_path("../evil/vm", run_id);
    assert_eq!(sanitized.parent(), Some(runs_dir.as_path()));
    let file_name = sanitized.file_name().and_then(|s| s.to_str()).unwrap();
    assert!(!file_name.contains('/'));
    assert!(!file_name.starts_with('.'));
}

#[test]
fn qemu_arch_accel_and_cross_arch_args() {
    assert_eq!(QemuArch::parse("amd64"), Some(QemuArch::Amd64));
    assert_eq!(QemuArch::parse("arm64"), Some(QemuArch::Arm64));
    assert_eq!(QemuArch::parse("riscv64"), Some(QemuArch::Riscv64));
    assert_eq!(QemuArch::parse("s390x"), None);

    assert_eq!(QemuArch::Amd64.default_qemu_bin(), "qemu-system-x86_64");
    assert_eq!(QemuArch::Arm64.default_qemu_bin(), "qemu-system-aarch64");
    assert_eq!(QemuArch::Riscv64.default_qemu_bin(), "qemu-system-riscv64");
    assert_eq!(QemuArch::Amd64.machine_base(), "q35");
    assert_eq!(QemuArch::Arm64.machine_base(), "virt");
    assert_eq!(QemuArch::Riscv64.machine_base(), "virt");

    for arch in [QemuArch::Amd64, QemuArch::Arm64, QemuArch::Riscv64] {
        if arch.is_host_arch() {
            assert_eq!(arch.effective_accel(None).unwrap(), QemuAccel::Kvm);
            assert_eq!(
                arch.effective_accel(Some(QemuAccel::Kvm)).unwrap(),
                QemuAccel::Kvm
            );
        } else {
            assert_eq!(arch.effective_accel(None).unwrap(), QemuAccel::Tcg);
            assert!(arch.effective_accel(Some(QemuAccel::Kvm)).is_err());
        }
        assert_eq!(
            arch.effective_accel(Some(QemuAccel::Tcg)).unwrap(),
            QemuAccel::Tcg
        );
    }

    let arm_fw = QemuFirmwareArg::Bios(PathBuf::from("/usr/share/AAVMF/AAVMF_CODE.fd"));
    let arm_args = build_qemu_args(&QemuLaunchSpec {
        arch: QemuArch::Arm64,
        firmware: Some(&arm_fw),
        disk_path: Path::new("/tmp/arm.qcow2"),
        seed_iso_path: Path::new("/tmp/seed.iso"),
        console_log_path: Path::new("/tmp/console.log"),
        ssh_port: 22223,
        memory_mb: 2048,
        cpus: 2,
        accel: QemuAccel::Tcg,
        restrict_net: true,
        share_devices: QemuShareDevices::None,
    });
    assert!(
        arm_args
            .windows(2)
            .any(|w| w == ["-machine", "virt,accel=tcg"])
    );
    assert!(
        arm_args
            .windows(2)
            .any(|w| w == ["-bios", "/usr/share/AAVMF/AAVMF_CODE.fd"])
    );

    let rv_fw = QemuFirmwareArg::Kernel(PathBuf::from(
        "/usr/lib/u-boot/qemu-riscv64_smode/uboot.elf",
    ));
    let rv_args = build_qemu_args(&QemuLaunchSpec {
        arch: QemuArch::Riscv64,
        firmware: Some(&rv_fw),
        disk_path: Path::new("/tmp/rv.qcow2"),
        seed_iso_path: Path::new("/tmp/seed.iso"),
        console_log_path: Path::new("/tmp/console.log"),
        ssh_port: 22224,
        memory_mb: 2048,
        cpus: 2,
        accel: QemuAccel::Tcg,
        restrict_net: true,
        share_devices: QemuShareDevices::None,
    });
    assert!(
        rv_args
            .windows(2)
            .any(|w| w == ["-machine", "virt,accel=tcg"])
    );
    assert!(
        rv_args
            .windows(2)
            .any(|w| w == ["-kernel", "/usr/lib/u-boot/qemu-riscv64_smode/uboot.elf"])
    );
}

#[test]
fn discovers_qemu_firmware_descriptors_and_override() {
    let tmp = tempfile::tempdir().unwrap();
    let desc_dir = tmp.path().join("firmware");
    std::fs::create_dir_all(&desc_dir).unwrap();

    let secboot_fw = tmp.path().join("AAVMF_SECBOOT.fd");
    let plain_fw = tmp.path().join("AAVMF_PLAIN.fd");
    let uboot_fw = tmp.path().join("u-boot-qemu.elf");
    std::fs::write(&secboot_fw, b"fw").unwrap();
    std::fs::write(&plain_fw, b"fw").unwrap();
    std::fs::write(&uboot_fw, b"uboot").unwrap();

    std::fs::write(
        desc_dir.join("10-secboot.json"),
        format!(
            r#"{{"interface-types":["uefi"],"features":["enrolled-keys"],"targets":[{{"architecture":"aarch64"}}],"mapping":{{"executable":{{"filename":"{}"}}}}}}"#,
            secboot_fw.display()
        ),
    )
    .unwrap();
    std::fs::write(
        desc_dir.join("20-plain.json"),
        format!(
            r#"{{"interface-types":["uefi"],"features":[],"targets":[{{"architecture":"aarch64"}}],"mapping":{{"executable":{{"filename":"{}"}}}}}}"#,
            plain_fw.display()
        ),
    )
    .unwrap();

    assert_eq!(
        discover_qemu_firmware_from_dirs(&[desc_dir.as_path()], "aarch64").as_deref(),
        Some(plain_fw.as_path())
    );
    assert_eq!(
        discover_qemu_firmware_from_dirs(&[desc_dir.as_path()], "riscv64"),
        None
    );

    assert_eq!(
        resolve_qemu_firmware(QemuArch::Arm64, Some(&plain_fw)).unwrap(),
        Some(QemuFirmwareArg::Bios(plain_fw))
    );
    assert_eq!(
        resolve_qemu_firmware(QemuArch::Riscv64, Some(&uboot_fw)).unwrap(),
        Some(QemuFirmwareArg::Kernel(uboot_fw))
    );
    assert!(
        resolve_qemu_firmware(QemuArch::Arm64, Some(Path::new("/nonexistent/QEMU_EFI.fd")))
            .is_err()
    );
}

#[test]
fn detects_compression_magic_and_builds_safe_decompress_commands() {
    assert_eq!(
        detect_compression_from_magic(&[0x1f, 0x8b, 0x08, 0x00]),
        ImageCompression::Gzip
    );
    assert_eq!(
        detect_compression_from_magic(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x04]),
        ImageCompression::Xz
    );
    assert_eq!(
        detect_compression_from_magic(&[0x28, 0xb5, 0x2f, 0xfd, 0x00]),
        ImageCompression::Zstd
    );
    assert_eq!(
        detect_compression_from_magic(b"BZh91AY"),
        ImageCompression::Bzip2
    );
    assert_eq!(
        detect_compression_from_magic(&[0x04, 0x22, 0x4d, 0x18, 0x64]),
        ImageCompression::Lz4
    );
    assert_eq!(
        detect_compression_from_magic(b"QFI\xfb\x00\x00\x00\x03"),
        ImageCompression::None
    );
    assert_eq!(
        detect_compression_from_magic(&[0x1f]),
        ImageCompression::None
    );
    assert_eq!(detect_compression_from_magic(&[]), ImageCompression::None);

    let src = Path::new("/tmp/-weird.qcow2.xz");
    let (bin, args) = build_decompress_command(ImageCompression::Xz, src).unwrap();
    assert_eq!(bin, "xz");
    assert_eq!(args, vec!["-d", "-c", "--", "/tmp/-weird.qcow2.xz"]);
    assert!(build_decompress_command(ImageCompression::None, src).is_none());
}

#[tokio::test]
async fn decompresses_gzip_image_and_verifies_sidecar_sha256() {
    let tmp = tempfile::tempdir().unwrap();
    let payload = b"QFI\xfb-synthetic-qcow2-payload-data-0123456789";
    let raw_path = tmp.path().join("raw.qcow2");
    let gz_path = tmp.path().join("img.qcow2.gz");
    let out_path = tmp.path().join("out.qcow2");
    std::fs::write(&raw_path, payload).unwrap();

    let gz_out = std::process::Command::new("gzip")
        .args(["-c", "--"])
        .arg(&raw_path)
        .output()
        .expect("gzip must be available");
    assert!(gz_out.status.success());
    std::fs::write(&gz_path, &gz_out.stdout).unwrap();

    assert_eq!(
        detect_compression_from_file(&gz_path).unwrap(),
        ImageCompression::Gzip
    );
    decompress_image_file(
        ImageCompression::Gzip,
        &gz_path,
        &out_path,
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&out_path).unwrap(), payload);

    // ensure_base_image on a local compressed image caches an unpacked copy
    // without overwriting the source archive.
    let gz_sha = sha256_file_hex(&gz_path).unwrap();
    let cfg = SandboxConfig {
        driver: crate::sandbox::SandboxDriverKind::Qemu,
        image: Some(gz_path.to_string_lossy().into_owned()),
        image_sha256: Some(gz_sha.clone()),
        ..Default::default()
    };
    let unpacked = ensure_base_image(&cfg).await.unwrap();
    assert_ne!(unpacked, gz_path);
    assert_eq!(std::fs::read(&unpacked).unwrap(), payload);
    assert_eq!(
        detect_compression_from_file(&gz_path).unwrap(),
        ImageCompression::Gzip
    );

    // Sidecar checksum verification succeeds for matching hashes and rejects tampering.
    let cached = tmp.path().join("cached.qcow2");
    std::fs::write(&cached, payload).unwrap();
    let unpacked_sha = sha256_file_hex(&cached).unwrap();
    write_sha256_sidecar(&cached, &gz_sha, &unpacked_sha).unwrap();
    assert!(verify_cached_image_sha256(&cached, &gz_sha).is_ok());
    assert!(verify_cached_image_sha256(&cached, &"0".repeat(64)).is_err());
    std::fs::write(&cached, b"corrupted").unwrap();
    assert!(verify_cached_image_sha256(&cached, &gz_sha).is_err());

    let _ = std::fs::remove_file(&unpacked);
}

#[test]
fn effective_accel_and_share_backend_matrix_for_linux_and_macos() {
    assert_eq!(
        QemuArch::Amd64
            .effective_accel_for(None, "linux", "amd64")
            .unwrap(),
        QemuAccel::Kvm
    );
    assert_eq!(
        QemuArch::Arm64
            .effective_accel_for(None, "linux", "amd64")
            .unwrap(),
        QemuAccel::Tcg
    );
    assert!(
        QemuArch::Amd64
            .effective_accel_for(Some(QemuAccel::Hvf), "linux", "amd64")
            .is_err()
    );
    assert_eq!(
        QemuArch::Arm64
            .effective_accel_for(None, "darwin", "arm64")
            .unwrap(),
        QemuAccel::Hvf
    );
    assert_eq!(
        QemuArch::Amd64
            .effective_accel_for(None, "darwin", "arm64")
            .unwrap(),
        QemuAccel::Tcg
    );
    assert!(
        QemuArch::Arm64
            .effective_accel_for(Some(QemuAccel::Kvm), "darwin", "arm64")
            .is_err()
    );
    assert!(
        QemuArch::Amd64
            .effective_accel_for(Some(QemuAccel::Hvf), "darwin", "arm64")
            .is_err()
    );

    assert_eq!(
        QemuGuestOs::Linux
            .effective_share_backend_for(None, "linux")
            .unwrap(),
        QemuShareBackend::VirtioFs
    );
    assert_eq!(
        QemuGuestOs::Linux
            .effective_share_backend_for(Some(QemuShareBackend::Plan9), "linux")
            .unwrap(),
        QemuShareBackend::Plan9
    );
    assert_eq!(
        QemuGuestOs::Linux
            .effective_share_backend_for(None, "darwin")
            .unwrap(),
        QemuShareBackend::Plan9
    );
    assert!(
        QemuGuestOs::Linux
            .effective_share_backend_for(Some(QemuShareBackend::VirtioFs), "darwin")
            .is_err()
    );
    assert_eq!(
        QemuGuestOs::FreeBsd
            .effective_share_backend_for(None, "linux")
            .unwrap(),
        QemuShareBackend::Plan9
    );
    assert!(
        QemuGuestOs::FreeBsd
            .effective_share_backend_for(Some(QemuShareBackend::VirtioFs), "linux")
            .is_err()
    );
}

#[test]
fn build_qemu_args_handles_hvf_arm64_and_plan9_mounts_with_commas() {
    let mounts = [
        QemuHostMount {
            tag: "work".into(),
            host_path: PathBuf::from("/src/a,b"),
            guest_path: "/work".into(),
            read_only: false,
        },
        QemuHostMount {
            tag: "ref-0".into(),
            host_path: PathBuf::from("/refs/linux"),
            guest_path: "/refs/linux".into(),
            read_only: true,
        },
    ];
    let args = build_qemu_args(&QemuLaunchSpec {
        arch: QemuArch::Arm64,
        firmware: None,
        disk_path: Path::new("/tmp/disk.qcow2"),
        seed_iso_path: Path::new("/tmp/seed.iso"),
        console_log_path: Path::new("/tmp/console.log"),
        ssh_port: 22225,
        memory_mb: 2048,
        cpus: 4,
        accel: QemuAccel::Hvf,
        restrict_net: true,
        share_devices: QemuShareDevices::Plan9(&mounts),
    });

    assert!(
        args.windows(2)
            .any(|w| w == ["-machine", "virt,accel=hvf,highmem=on"])
    );
    assert!(args.windows(2).any(|w| w == ["-cpu", "host"]));
    assert!(!args.iter().any(|a| a.contains("memory-backend-memfd")));
    assert!(
        args.windows(2)
            .any(|w| w == ["-fsdev", "local,id=fs0,path=/src/a,,b,security_model=none"])
    );
    assert!(
        args.windows(2)
            .any(|w| w == ["-device", "virtio-9p-pci,fsdev=fs0,mount_tag=work"])
    );
    assert!(args.windows(2).any(|w| {
        w == [
            "-fsdev",
            "local,id=fs1,path=/refs/linux,security_model=none,readonly=on",
        ]
    }));

    // Commas in -drive disk/seed paths and -chardev socket paths must be doubled.
    let sock_path = Path::new("/tmp/v,fs/sock");
    let sockets = [("work", sock_path)];
    let comma_args = build_qemu_args(&QemuLaunchSpec {
        arch: QemuArch::Amd64,
        firmware: None,
        disk_path: Path::new("/tmp/a,b/disk.qcow2"),
        seed_iso_path: Path::new("/tmp/c,d/seed.iso"),
        console_log_path: Path::new("/tmp/console.log"),
        ssh_port: 22226,
        memory_mb: 1024,
        cpus: 2,
        accel: QemuAccel::Tcg,
        restrict_net: true,
        share_devices: QemuShareDevices::VirtioFs(&sockets),
    });
    assert!(
        comma_args
            .windows(2)
            .any(|w| w == ["-drive", "file=/tmp/a,,b/disk.qcow2,format=qcow2,if=virtio"])
    );
    assert!(comma_args.windows(2).any(|w| {
        w == [
            "-drive",
            "file=/tmp/c,,d/seed.iso,media=cdrom,readonly=on,if=virtio",
        ]
    }));
    assert!(
        comma_args
            .windows(2)
            .any(|w| w == ["-chardev", "socket,id=vfs0,path=/tmp/v,,fs/sock"])
    );
}

#[test]
fn render_cloud_init_supports_linux_plan9_and_freebsd_nuageinit() {
    let mounts = vec![
        QemuHostMount {
            tag: "work".into(),
            host_path: PathBuf::from("/src/app"),
            guest_path: "/work".into(),
            read_only: false,
        },
        QemuHostMount {
            tag: "ref-0".into(),
            host_path: PathBuf::from("/src/linux"),
            guest_path: "/refs/linux".into(),
            read_only: true,
        },
    ];
    let keys = CloudInitSshKeys {
        client_pubkey: "ssh-ed25519 AAAA client",
        root_pubkey: "ssh-ed25519 CCCC root",
        host_privkey_pem: "key-line",
        host_pubkey: "ssh-ed25519 BBBB host",
    };

    let linux_9p = render_cloud_init_user_data(&CloudInitSpec {
        guest_os: QemuGuestOs::Linux,
        share_backend: QemuShareBackend::Plan9,
        ssh_user: "devacp",
        keys: &keys,
        mounts: &mounts,
        git_overlay: None,
    });
    assert!(linux_9p.contains("'9p'"));
    assert!(linux_9p.contains("'trans=virtio,version=9p2000.L,rw,nofail'"));
    assert!(linux_9p.contains("'trans=virtio,version=9p2000.L,ro,nofail'"));

    let bsd = render_cloud_init_user_data(&CloudInitSpec {
        guest_os: QemuGuestOs::FreeBsd,
        share_backend: QemuShareBackend::Plan9,
        ssh_user: "devacp",
        keys: &keys,
        mounts: &mounts,
        git_overlay: None,
    });
    assert!(bsd.contains("disable_root: false"));
    assert!(bsd.contains("vtnet0:"));
    assert!(bsd.contains("dhcp4: true"));
    assert!(bsd.contains("kldload virtio_p9fs || true"));
    assert!(bsd.contains("mkdir -p ''/work''"));
    assert!(bsd.contains("mount -t p9fs -o rw ''work'' ''/work''"));
    assert!(bsd.contains("mount -t p9fs -o ro ''ref-0'' ''/refs/linux''"));
    assert!(bsd.contains("PermitRootLogin prohibit-password"));
    assert!(!bsd.contains("growpart:"));
    assert!(!bsd.contains(ROOT_SSHD_DROPIN_PATH));
}

#[test]
fn read_console_tail_seeks_to_last_max_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("console.log");
    let mut content = "H".repeat(4096);
    content.push_str("TAIL_MARKER");
    std::fs::write(&log, &content).unwrap();

    let tail = read_console_tail(&log, 11);
    assert_eq!(tail, "TAIL_MARKER");

    let short = tmp.path().join("short.log");
    std::fs::write(&short, "  hi  \n").unwrap();
    assert_eq!(read_console_tail(&short, 64), "hi");
}

#[test]
fn collect_qemu_mounts_applies_protect_git_modes_and_rejects_symlinks() {
    let dir = crate::test_support::init_git_repo(&[("src/lib.rs", "pub fn x() {}\n")]);
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let refs = RefRepoRegistry::default();

    // Default (Ro) with rw mount exports work-git RO right after work.
    let ro_cfg = SandboxConfig {
        driver: crate::sandbox::SandboxDriverKind::Qemu,
        image: Some("/tmp/vm.qcow2".into()),
        mount: SandboxMountMode::Rw,
        ..Default::default()
    };
    let ro_plan = collect_qemu_mounts(&ro_cfg, &repo, &refs, None).unwrap();
    assert_eq!(ro_plan.git_overlay, Some(QemuGitOverlay::RoShare));
    assert_eq!(ro_plan.mounts.len(), 2);
    assert_eq!(ro_plan.mounts[0].tag, "work");
    assert_eq!(ro_plan.mounts[1].tag, "work-git");
    assert_eq!(ro_plan.mounts[1].guest_path, "/work/.git");
    assert!(ro_plan.mounts[1].read_only);
    assert_eq!(ro_plan.mounts[1].host_path, repo.root.join(".git"));

    // Ro with ro mount skips redundant overlay.
    let ro_on_ro_cfg = SandboxConfig {
        mount: SandboxMountMode::Ro,
        ..ro_cfg.clone()
    };
    let ro_on_ro_plan = collect_qemu_mounts(&ro_on_ro_cfg, &repo, &refs, None).unwrap();
    assert_eq!(ro_on_ro_plan.git_overlay, None);
    assert_eq!(ro_on_ro_plan.mounts.len(), 1);

    // Mask applies on both rw and ro mounts without exporting work-git.
    for mount_mode in [SandboxMountMode::Rw, SandboxMountMode::Ro] {
        let mask_cfg = SandboxConfig {
            mount: mount_mode,
            protect_git: Some(SandboxGitProtection::Mask),
            ..ro_cfg.clone()
        };
        let mask_plan = collect_qemu_mounts(&mask_cfg, &repo, &refs, None).unwrap();
        assert_eq!(mask_plan.git_overlay, Some(QemuGitOverlay::MaskDir));
        assert_eq!(mask_plan.mounts.len(), 1);
    }

    // Off leaves .git unprotected.
    let off_cfg = SandboxConfig {
        protect_git: Some(SandboxGitProtection::Off),
        ..ro_cfg.clone()
    };
    let off_plan = collect_qemu_mounts(&off_cfg, &repo, &refs, None).unwrap();
    assert_eq!(off_plan.git_overlay, None);
    assert_eq!(off_plan.mounts.len(), 1);

    // Linked worktree (.git file): Linux uses RoFile/MaskFile, FreeBSD rejects.
    let wt_parent = tempfile::tempdir().unwrap();
    let wt_path = wt_parent.path().join("wt-qemu");
    crate::test_support::run_git(
        dir.path(),
        &[
            "worktree",
            "add",
            "-b",
            "feat/qemu-protect-git",
            "--",
            wt_path.to_str().unwrap(),
        ],
    );
    let wt_repo = RepoContext::discover(Some(&wt_path)).unwrap();
    assert!(wt_repo.is_worktree);

    let wt_ro = collect_qemu_mounts(&ro_cfg, &wt_repo, &refs, None).unwrap();
    assert_eq!(wt_ro.git_overlay, Some(QemuGitOverlay::RoFile));
    assert_eq!(wt_ro.mounts.len(), 1);

    let wt_mask_cfg = SandboxConfig {
        protect_git: Some(SandboxGitProtection::Mask),
        ..ro_cfg.clone()
    };
    let wt_mask = collect_qemu_mounts(&wt_mask_cfg, &wt_repo, &refs, None).unwrap();
    assert_eq!(wt_mask.git_overlay, Some(QemuGitOverlay::MaskFile));
    assert_eq!(wt_mask.mounts.len(), 1);

    for mode in [SandboxGitProtection::Ro, SandboxGitProtection::Mask] {
        let bsd_wt_cfg = SandboxConfig {
            os: Some("freebsd".into()),
            protect_git: Some(mode),
            ..ro_cfg.clone()
        };
        let err = collect_qemu_mounts(&bsd_wt_cfg, &wt_repo, &refs, None).unwrap_err();
        assert!(
            err.to_string().contains("FreeBSD QEMU sandboxes"),
            "unexpected FreeBSD worktree error: {err}"
        );
    }

    // Symlinked .git is rejected.
    #[cfg(unix)]
    {
        let sym_dir = tempfile::tempdir().unwrap();
        let real_git = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(real_git.path(), sym_dir.path().join(".git")).unwrap();
        let sym_repo = RepoContext {
            root: sym_dir.path().to_path_buf(),
            display_root: None,
            is_git: true,
            branch: None,
            head_short: None,
            is_worktree: false,
            common_root: None,
        };
        let err = collect_qemu_mounts(&ro_cfg, &sym_repo, &refs, None).unwrap_err();
        assert!(
            err.to_string()
                .contains("Refusing to mount symlinked '.git'"),
            "unexpected symlink error: {err}"
        );
    }
}

#[test]
fn render_cloud_init_and_probe_cover_git_overlays() {
    let keys = CloudInitSshKeys {
        client_pubkey: "ssh-ed25519 AAAA client",
        root_pubkey: "ssh-ed25519 CCCC root",
        host_privkey_pem: "key-line",
        host_pubkey: "ssh-ed25519 BBBB host",
    };
    let work_and_git = vec![
        QemuHostMount {
            tag: "work".into(),
            host_path: PathBuf::from("/src/app"),
            guest_path: "/work".into(),
            read_only: false,
        },
        QemuHostMount {
            tag: "work-git".into(),
            host_path: PathBuf::from("/src/app/.git"),
            guest_path: "/work/.git".into(),
            read_only: true,
        },
    ];
    let work_only = &work_and_git[..1];

    let linux_ro_share = render_cloud_init_user_data(&CloudInitSpec {
        guest_os: QemuGuestOs::Linux,
        share_backend: QemuShareBackend::VirtioFs,
        ssh_user: "devacp",
        keys: &keys,
        mounts: &work_and_git,
        git_overlay: Some(QemuGitOverlay::RoShare),
    });
    assert!(linux_ro_share.contains("[ 'work-git', '/work/.git', 'virtiofs', 'ro', '0', '0' ]"));
    assert!(!linux_ro_share.contains("[ mkdir, -p, '/work/.git' ]"));

    let linux_9p_ro_share = render_cloud_init_user_data(&CloudInitSpec {
        guest_os: QemuGuestOs::Linux,
        share_backend: QemuShareBackend::Plan9,
        ssh_user: "devacp",
        keys: &keys,
        mounts: &work_and_git,
        git_overlay: Some(QemuGitOverlay::RoShare),
    });
    assert!(linux_9p_ro_share.contains(
        "[ 'work-git', '/work/.git', '9p', 'trans=virtio,version=9p2000.L,ro', '0', '0' ]"
    ));

    let linux_mask_dir = render_cloud_init_user_data(&CloudInitSpec {
        guest_os: QemuGuestOs::Linux,
        share_backend: QemuShareBackend::VirtioFs,
        ssh_user: "devacp",
        keys: &keys,
        mounts: work_only,
        git_overlay: Some(QemuGitOverlay::MaskDir),
    });
    assert!(linux_mask_dir.contains(
        "[ 'tmpfs', '/work/.git', 'tmpfs', 'ro,noexec,nosuid,size=1m,mode=0555', '0', '0' ]"
    ));

    let linux_ro_file = render_cloud_init_user_data(&CloudInitSpec {
        guest_os: QemuGuestOs::Linux,
        share_backend: QemuShareBackend::VirtioFs,
        ssh_user: "devacp",
        keys: &keys,
        mounts: work_only,
        git_overlay: Some(QemuGitOverlay::RoFile),
    });
    assert!(
        linux_ro_file
            .contains("mount --bind /work/.git /work/.git && mount -o remount,bind,ro /work/.git")
    );

    let linux_mask_file = render_cloud_init_user_data(&CloudInitSpec {
        guest_os: QemuGuestOs::Linux,
        share_backend: QemuShareBackend::VirtioFs,
        ssh_user: "devacp",
        keys: &keys,
        mounts: work_only,
        git_overlay: Some(QemuGitOverlay::MaskFile),
    });
    assert!(
        linux_mask_file
            .contains("mount --bind /dev/null /work/.git && mount -o remount,bind,ro /work/.git")
    );

    let bsd_ro_share = render_cloud_init_user_data(&CloudInitSpec {
        guest_os: QemuGuestOs::FreeBsd,
        share_backend: QemuShareBackend::Plan9,
        ssh_user: "devacp",
        keys: &keys,
        mounts: &work_and_git,
        git_overlay: Some(QemuGitOverlay::RoShare),
    });
    assert!(bsd_ro_share.contains("mount -t p9fs -o ro ''work-git'' ''/work/.git''"));
    assert!(!bsd_ro_share.contains("mkdir -p ''/work/.git''"));

    let bsd_mask_dir = render_cloud_init_user_data(&CloudInitSpec {
        guest_os: QemuGuestOs::FreeBsd,
        share_backend: QemuShareBackend::Plan9,
        ssh_user: "devacp",
        keys: &keys,
        mounts: work_only,
        git_overlay: Some(QemuGitOverlay::MaskDir),
    });
    assert!(bsd_mask_dir.contains("kldload tmpfs || true"));
    assert!(
        bsd_mask_dir
            .contains("mount -t tmpfs -o ro,noexec,nosuid,size=1m,mode=0555 tmpfs ''/work/.git''")
    );

    let linux_probe = git_overlay_probe_argv(QemuGuestOs::Linux);
    assert_eq!(&linux_probe[..2], ["sh", "-c"]);
    assert!(
        linux_probe[2].contains("/proc/self/mountinfo") && linux_probe[2].contains("/work/.git")
    );

    let bsd_probe = git_overlay_probe_argv(QemuGuestOs::FreeBsd);
    assert_eq!(&bsd_probe[..2], ["sh", "-c"]);
    assert!(bsd_probe[2].contains("read-only") && bsd_probe[2].contains("/work/\\.git"));
}
