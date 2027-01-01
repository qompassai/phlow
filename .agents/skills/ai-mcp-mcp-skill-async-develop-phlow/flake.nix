# local-flow-agent: the programs this skill names, pinned. The comment after each package is the line that names it.
#
# Named by the skill but not supplied here:
#   /opt/phlow/bin/phlow: installed on this estate only (SKILL.md:172)
{
  description = "local-flow-agent: the environment this skill runs in";

  # One nixpkgs revision for every estate skill.
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/efdebbee251d09c87c475cbae68acb32e5dee5ec";

  outputs =
    { nixpkgs, ... }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      shell = pkgs.mkShellNoCC {
        packages = [
          pkgs.cargo # SKILL.md:138, SKILL.md:140
          pkgs.gcc # SKILL.md:138, SKILL.md:140
          pkgs.git # SKILL.md:33, SKILL.md:147
          pkgs.python3 # SKILL.md:146
          pkgs.ruff # SKILL.md:144, SKILL.md:145
          pkgs.rustc # SKILL.md:138, SKILL.md:140
        ];
      };
    in
    {
      devShells.${system}.default = shell;

      # Fails unless every program above resolves.
      checks.${system}.default =
        pkgs.runCommandLocal "local-flow-agent-tools" { inherit (shell) nativeBuildInputs; }
          ''
            for tool in cargo cc git python3 ruff rustc; do command -v "$tool" || exit 1; done
            touch "$out"
          '';
    };
}
