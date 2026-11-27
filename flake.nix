{
  description = "A three-column Markdown merge editor";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems =
        function:
        nixpkgs.lib.genAttrs systems (system: function nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (
        pkgs:
        let
          notes-organizer = pkgs.rustPlatform.buildRustPackage {
            pname = "notes-organizer";
            version = "0.1.0";

            src = pkgs.lib.cleanSourceWith {
              src = ./.;
              filter =
                path: _type:
                !builtins.elem (baseNameOf path) [
                  "target"
                  "result"
                  ".direnv"
                ];
            };

            cargoLock.lockFile = ./Cargo.lock;

            nativeBuildInputs = [
              pkgs.pkg-config
              pkgs.wrapGAppsHook4
            ];

            buildInputs = [ pkgs.gtk4 ];

            meta = {
              description = "Merge small Markdown files into a larger document";
              mainProgram = "notes-organizer";
              platforms = systems;
            };
          };
        in
        {
          default = notes-organizer;
          inherit notes-organizer;
        }
      );

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [
            pkgs.cargo
            pkgs.clippy
            pkgs.gtk4
            pkgs.pkg-config
            pkgs.rustc
            pkgs.rustfmt
          ];
        };
      });

      checks = forAllSystems (pkgs: {
        default = self.packages.${pkgs.system}.default;
      });

      apps = forAllSystems (pkgs: {
        default = {
          type = "app";
          program = "${self.packages.${pkgs.system}.default}/bin/notes-organizer";
        };
      });
    };
}
