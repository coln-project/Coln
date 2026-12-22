-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.Top (
  loadRealmsFromFile,
  lowerRealm,
  lowerRealms,
  generateTs,
  generateIr,
  irPretty,
)
where

import Coln.Backend.TypeScript.Assemble (asm)
import Coln.Backend.TypeScript.Generate (genRealmModule)
import Coln.Common
import Coln.Core.Globals
import Coln.Diagnostics (ColnCode)
import Coln.FLIR qualified as FLIR
import Coln.FLIR.Top (sirToFLIR)
import Coln.Frontend.Parser (topFromText)
import Coln.MIR.Top (coreToMIR, interpGlobals)
import Coln.SIR.Realm qualified as SIR
import Coln.SIR.Top (mirToSIR)

import SExp.Datum (serMany)
import SExp.Printer ()

import Prettyprinter (vsep)
import Prettyprinter.Render.Text (renderStrict)

loadRealmsFromFile :: Reporter ColnCode -> File -> IO (OMap Name SIR.Realm)
loadRealmsFromFile r f = do
  globals <- topFromText r f
  pure $ lowerRealms globals

lowerRealm :: Globals -> Realm -> SIR.Realm
lowerRealm globals realm = do
  let globalEnv = interpGlobals globals
  mirToSIR (coreToMIR globalEnv realm)

lowerRealms :: Globals -> OMap Name SIR.Realm
lowerRealms globals = do
  let globalEnv = interpGlobals globals
  fmap (mirToSIR . coreToMIR globalEnv) globals.realms

render :: DDoc -> Text
render = renderStrict . layoutPretty defaultLayoutOptions

generateTs :: Name -> SIR.Realm -> Text
generateTs x = render . asm . genRealmModule x

generateIr :: SIR.Realm -> FLIR.Module
generateIr = sirToFLIR

irPretty :: FLIR.Module -> Text
irPretty = render . vsep . fmap pretty . serMany
