-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.Core.Globals where

import Data.Map.Ordered qualified as OMap
import Data.Maybe (mapMaybe)

import Coln.Common
import Coln.Core.Memoed qualified as M
import Coln.Core.Params
import Coln.Core.Syntax qualified as S
import Coln.Core.Value qualified as V

-- Definitions
--------------------------------------------------------------------------------

data Definition = Definition
  { body :: M.El D
  , ty :: V.Ty N
  , reflected :: V.El N
  , mode :: Mode
  , attrs :: [Attr]
  , isRootTheory :: Bool
  }

mkDefinition :: Name -> V.Ty N -> M.El D -> Mode -> Definition
mkDefinition x ty tm m = do
  let neu = V.reflect (V.GlobalVar (V.namedGlobal x neu)) V.Id ty (Just tm.val)
  Definition tm ty neu m [] False

-- Global environment
--------------------------------------------------------------------------------

newtype Realm = Realm (S.RecordType S.El S.Ty)

data GlobalEntry
  = SourceDefinition Definition
  | GeneratedHelper S.ClosedDefinition

globalBody :: GlobalEntry -> S.El D
globalBody = \case
  SourceDefinition def -> def.body.stx
  GeneratedHelper helper -> helper.body

data Globals = Globals
  { entries :: OMap DefinitionId GlobalEntry
  , attrStack :: [Attr]
  }

emptyGlobals :: Globals
emptyGlobals = Globals OMap.empty []

addDefinition :: Name -> Definition -> Globals -> Globals
addDefinition n e g =
  let identity = DefinitionId (BwdNil :> n)
      entry = SourceDefinition e{attrs = g.attrStack}
   in g{entries = g.entries OMap.>| (identity, entry), attrStack = []}

addGeneratedHelper :: DefinitionId -> S.ClosedDefinition -> Globals -> Globals
addGeneratedHelper identity helper g =
  g{entries = g.entries OMap.>| (identity, GeneratedHelper helper)}

pushAttr :: Attr -> Globals -> Globals
pushAttr x g = g{attrStack = x : g.attrStack}

instance Lookup Globals Name Definition where
  lookup gs x = case OMap.lookup (DefinitionId (BwdNil :> x)) gs.entries of
    Just (SourceDefinition def) -> Just def
    _ -> Nothing

sourceDefinitions :: Globals -> [(Name, Definition)]
sourceDefinitions g = mapMaybe sourceDefinition (OMap.assocs g.entries)
 where
  sourceDefinition (DefinitionId (BwdNil :> name), SourceDefinition def) = Just (name, def)
  sourceDefinition _ = Nothing

rootTheories :: Globals -> [(Name, Realm)]
rootTheories = mapMaybe rootTheory . sourceDefinitions
 where
  rootTheory :: (Name, Definition) -> Maybe (Name, Realm)
  rootTheory (name, def)
    | def.isRootTheory = case def.body.stx of
        S.Code TheoryU (S.Record sig) -> Just (name, Realm sig)
        _ -> panic "root theory has no record signature"
    | otherwise = Nothing
