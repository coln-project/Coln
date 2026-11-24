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

data Definition (s :: DefinitionScope) = Definition
  { body :: M.El D
  , ty :: V.Ty N
  , reflected :: V.El N
  , mode :: Mode
  , attrs :: [Attr]
  }

mkDefinition :: Name -> V.Ty N -> M.El D -> Mode -> Definition s
mkDefinition x ty tm m = do
  let neu = V.reflect (V.GlobalVar (V.namedGlobal x neu)) V.Id ty (Just tm.val)
  Definition tm ty neu m []

-- Global environment
--------------------------------------------------------------------------------

data Realm = Realm
  { rootType :: M.Ty N
  , realmDefinitions :: OMap Name (Definition Local)
  }

data GlobalEntry
  = SourceDefinition (Definition Global)
  | GeneratedHelper S.ClosedDefinition

globalBody :: GlobalEntry -> S.El D
globalBody = \case
  SourceDefinition def -> def.body.stx
  GeneratedHelper helper -> helper.body

data Globals = Globals
  { entries :: OMap DefinitionId GlobalEntry
  , realms :: OMap Name Realm
  , attrStack :: [Attr]
  }

emptyGlobals :: Globals
emptyGlobals = Globals OMap.empty OMap.empty []

addDefinition :: Name -> Definition Global -> Globals -> Globals
addDefinition n e g =
  let identity = DefinitionId (BwdNil :> n)
      entry = SourceDefinition e{attrs = g.attrStack}
   in g{entries = g.entries OMap.>| (identity, entry), attrStack = []}

addGeneratedHelper :: DefinitionId -> S.ClosedDefinition -> Globals -> Globals
addGeneratedHelper identity helper g =
  g{entries = g.entries OMap.>| (identity, GeneratedHelper helper)}

addRealm :: Name -> Realm -> Globals -> Globals
addRealm n r g = g{realms = g.realms OMap.>| (n, r)}

pushAttr :: Attr -> Globals -> Globals
pushAttr x g = g{attrStack = x : g.attrStack}

instance Lookup Globals Name (Definition Global) where
  lookup gs x = case OMap.lookup (DefinitionId (BwdNil :> x)) gs.entries of
    Just (SourceDefinition def) -> Just def
    _ -> Nothing

instance ToList Globals (Name, Definition Global) where
  toList g = mapMaybe sourceDefinition (OMap.assocs g.entries)
   where
    sourceDefinition (DefinitionId (BwdNil :> name), SourceDefinition def) = Just (name, def)
    sourceDefinition _ = Nothing
