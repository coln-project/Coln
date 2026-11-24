-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.Core.Globals where

import Data.Map.Ordered qualified as OMap

import Coln.Common
import Coln.Core.Memoed qualified as M
import Coln.Core.Params
import Coln.Core.Syntax qualified as S
import Coln.Core.Value qualified as V
import Data.Map.Strict qualified as Map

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

data Globals = Globals
  { definitions :: OMap Name (Definition Global)
  , realms :: OMap Name Realm
  , attrStack :: [Attr]
  , declarations :: Map DefinitionId S.ClosedDefinition
  }

emptyGlobals :: Globals
emptyGlobals = Globals OMap.empty OMap.empty [] Map.empty

addDefinition :: Name -> Definition Global -> Globals -> Globals
addDefinition n e g = g{definitions = g.definitions OMap.>| (n, e{attrs = g.attrStack}), attrStack = []}

addRealm :: Name -> Realm -> Globals -> Globals
addRealm n r g = g{realms = g.realms OMap.>| (n, r)}

pushAttr :: Attr -> Globals -> Globals
pushAttr x g = g{attrStack = x : g.attrStack}

instance Lookup Globals Name (Definition Global) where
  lookup gs x = OMap.lookup x gs.definitions

instance ToList Globals (Name, Definition Global) where
  toList ge = OMap.assocs ge.definitions
