{
  description = "OWLD — low-resource live wallpaper engine for Wayland";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in {
      packages = forAll (pkgs: {
        default = pkgs.rustPlatform.buildRustPackage {
          pname = "owld";
          version = "0.3.0";
          src = ../..;
          cargoLock.lockFile = ../../Cargo.lock;
          buildFeatures = [];
          postInstall = ''
            install -Dm644 packaging/systemd/owld.service \
              $out/lib/systemd/user/owld.service
          '';
          meta = with pkgs.lib; {
            description = "Low-resource live wallpaper engine for Wayland";
            license = licenses.gpl3Plus;
            platforms = platforms.linux;
          };
        };
      });
    };
}
