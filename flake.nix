{
  description = "renixspect — interactive TUI for inspecting Nix flakes and expressions (a nix-inspect variant)";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
    in
    {
      packages = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = self.packages.${system}.renixspect;
          renixspect = pkgs.rustPlatform.buildRustPackage {
            pname = "renixspect";
            version = "0.1.0";

            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;

            nativeBuildInputs = [ pkgs.makeWrapper ];

            # renixspect shells out to `nix eval` / `nix repl` at runtime,
            # so put Nix on the wrapped binary's PATH.
            postInstall = ''
              wrapProgram $out/bin/renixspect \
                --prefix PATH : "${pkgs.lib.makeBinPath [ pkgs.nix ]}"
            '';

            meta = {
              description = "Interactive TUI for inspecting Nix flakes and expressions";
              license = pkgs.lib.licenses.mit;
              mainProgram = "renixspect";
              platforms = systems;
            };
          };
        }
      );

      apps = forAllSystems (
        system:
        {
          default = {
            type = "app";
            program = "${self.packages.${system}.renixspect}/bin/renixspect";
          };
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = pkgs.mkShell {
            inputsFrom = [ self.packages.${system}.renixspect ];
            packages = with pkgs; [
              cargo
              rustc
              rust-analyzer
              pkg-config
              nix
            ];
          };
        }
      );

      formatter = forAllSystems (system: nixpkgs.legacyPackages.${system}.nixfmt);
    };
}
