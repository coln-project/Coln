{ mkDerivation, base, base64, bytestring, diagnostician, flatparse
, lib, prettyprinter, QuickCheck, tasty, tasty-golden, tasty-hunit
, tasty-quickcheck, text, vector
}:
mkDerivation {
  pname = "coln-flir";
  version = "0.1.0.0";
  src = ./.;
  libraryHaskellDepends = [
    base base64 bytestring diagnostician flatparse prettyprinter text
    vector
  ];
  testHaskellDepends = [
    base bytestring diagnostician flatparse prettyprinter QuickCheck
    tasty tasty-golden tasty-hunit tasty-quickcheck text
  ];
  license = "(Apache-2.0 OR MIT)";
}
