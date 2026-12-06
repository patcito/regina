import Lake
open Lake DSL

require aeneas from "/usr/local/share/aeneas/backends/lean"

package reginaVerification where
  packagesDir := "/usr/local/share/aeneas/backends/lean/.lake/packages"

lean_lib ReginaVerify
