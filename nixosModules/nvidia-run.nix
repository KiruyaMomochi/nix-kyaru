{ config
, lib
, pkgs
, ...
}:
let
  inherit (lib) elem mkIf mkOption types;

  nvidiaEnabled =
    elem "nvidia" config.services.xserver.videoDrivers
    || config.hardware.nvidia.datacenter.enable;

  cfg = config.kyaru.nvidiaRun;

  nvidiaRunPkg = pkgs.writeShellApplication {
    name = "nvidia-run";
    runtimeInputs = [ pkgs.coreutils ];
    text = ''
      conf=/run/booted-system/etc/tmpfiles.d/graphics-driver.conf
      if [[ ! -r $conf ]]; then
        echo "nvidia-run: cannot read $conf" >&2
        exit 1
      fi

      booted_drv=""
      booted_drv32=""
      while read -r ftype dst _ _ _ _ target || [[ -n $ftype ]]; do
        ftype=''${ftype//\'/}
        dst=''${dst//\'/}
        target=''${target//\'/}
        [[ $ftype == L* && -n $target ]] || continue
        case $dst in
          /run/opengl-driver) booted_drv=$target ;;
          /run/opengl-driver-32) [[ $target == /* ]] && booted_drv32=$target ;;
        esac
      done < "$conf"

      if [[ -z $booted_drv || ! -d $booted_drv/lib ]]; then
        echo "nvidia-run: failed to resolve booted /run/opengl-driver from $conf" >&2
        exit 1
      fi

      current_drv=$(readlink -f /run/opengl-driver 2>/dev/null || true)
      resolved_booted=$(readlink -f "$booted_drv")
      kmod_ver=""
      if [[ -r /sys/module/nvidia/version ]]; then
        read -r kmod_ver < /sys/module/nvidia/version || true
      fi

      if [[ $# -eq 0 || $1 == "-h" || $1 == "--help" ]]; then
        echo "Usage: nvidia-run <command> [args...]"
        echo ""
        echo "Run a single process against the graphics/CUDA userspace matching"
        echo "/run/booted-system without mutating /run/opengl-driver globally."
        echo ""
        echo "  kernel nvidia module : ''${kmod_ver:-not loaded}"
        echo "  booted driver path   : $resolved_booted"
        echo "  current driver path  : ''${current_drv:-missing}"
        exit 0
      fi

      if [[ -z ''${NVIDIA_RUN_QUIET:-} && $current_drv != "$resolved_booted" ]]; then
        echo "[nvidia-run] driver mismatch detected; binding process to booted driver''${kmod_ver:+ ($kmod_ver)}: $resolved_booted" >&2
      fi

      lib_dirs=("$booted_drv/lib")
      if [[ -n $booted_drv32 && -d $booted_drv32/lib ]]; then
        lib_dirs+=("$booted_drv32/lib")
      fi
      printf -v ld_prefix '%s:' "''${lib_dirs[@]}"
      ld_prefix=''${ld_prefix%:}
      export LD_LIBRARY_PATH="$ld_prefix''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

      shopt -s nullglob
      icds=("$booted_drv"/share/vulkan/icd.d/*.json)
      if [[ -n $booted_drv32 ]]; then
        icds+=("$booted_drv32"/share/vulkan/icd.d/*.json)
      fi
      shopt -u nullglob
      if (( ''${#icds[@]} > 0 )); then
        printf -v vk_files '%s:' "''${icds[@]}"
        export VK_DRIVER_FILES="''${vk_files%:}"
      fi

      egl_dirs=()
      [[ -d $booted_drv/share/glvnd/egl_vendor.d ]] && egl_dirs+=("$booted_drv/share/glvnd/egl_vendor.d")
      [[ -n $booted_drv32 && -d $booted_drv32/share/glvnd/egl_vendor.d ]] && egl_dirs+=("$booted_drv32/share/glvnd/egl_vendor.d")
      if (( ''${#egl_dirs[@]} > 0 )); then
        printf -v egl_joined '%s:' "''${egl_dirs[@]}"
        export __EGL_VENDOR_LIBRARY_DIRS="''${egl_joined%:}"
      fi

      if [[ -e /run/booted-system/sw/bin/nvidia-smi ]]; then
        nv_bin=$(dirname "$(readlink -f /run/booted-system/sw/bin/nvidia-smi)")
        export PATH="$nv_bin:$PATH"
      fi

      exec "$@"
    '';
  };
in
{
  options.kyaru.nvidiaRun.enable = mkOption {
    type = types.bool;
    default = config.hardware.graphics.enable && nvidiaEnabled;
    example = true;
    description = ''
      Install `nvidia-run`, an opt-in process wrapper that binds CUDA, OpenGL,
      EGL, Vulkan, and `nvidia-smi` to `/run/booted-system`'s graphics driver
      when a `nixos-rebuild switch` has updated `/run/opengl-driver` ahead of a
      pending reboot (NixOS/nixpkgs#255070).
    '';
  };

  config = mkIf cfg.enable {
    environment.systemPackages = [ nvidiaRunPkg ];
  };
}
