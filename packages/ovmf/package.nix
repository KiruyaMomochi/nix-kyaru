{ OVMF }:
let
  intelGopPatches = [
    ./Use-the-default-vbt-released-with-GOP-driver.patch
    ./Integrate-IntelGopDriver-into-OVMF.patch
    ./OvmfPkg-add-IgdAssignmentDxe.patch
    ./acrn-edk2-gop.patch
  ];
in
(OVMF.override {
  # Keep OVMFFull's network/TPM features, but not its Secure Boot defaults.
  httpSupport = true;
  tpmSupport = true;
  tlsSupport = true;
  fdSize4MB = true;
  # Legacy IGD assignment uses i440fx without SMM. edk2 deliberately deadloops
  # with Secure Boot + writable pflash + no SMM (QemuFlash.c), so neither Secure
  # Boot nor the QEMU-based Microsoft-key enrollment is valid for this variant.
  systemManagementModeRequired = false;
  secureBoot = false;
  msVarsTemplate = false;
}).overrideAttrs (old: {
  # edk2.mkDerivation inherits edk2.src, not edk2's patches/postPatch.
  # Patch the actual firmware derivation, preserving nixpkgs' own patches.
  patches = (old.patches or [ ]) ++ intelGopPatches;
  postPatch = (old.postPatch or "") + ''
    cp ${./IntelGopDriver.efi} OvmfPkg/IntelGop/IntelGopDriver.efi
    cp ${./Vbt.bin} OvmfPkg/Vbt/Vbt.bin
  '';
})
