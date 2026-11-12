-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.Elaborator.Environment where

import Coln.Common
import Coln.Core hiding (Definition (..))
import Coln.Core.Value qualified as BN (BareNeutral (..))
import Coln.Core.Value qualified as V
import Coln.Elaborator.Diagnostics

-- * Scope

data Scope = Scope
  { len :: Int
  , ctx :: Bwd (AbsEntry, ScopeEntry)
  , mode :: Mode
  }

data BindingRole
  = ParameterBinding Mode
  | DefinitionBinding

data ScopeEntry = ScopeEntry
  { value :: V.El N
  , typ :: V.Ty N
  , bindingMode :: Mode
  , role :: BindingRole
  }

lock :: Scope -> Scope
lock sc = sc{mode = Conjunctive, ctx = fmap (\(x, b) -> (x, b{bindingMode = Inductive})) sc.ctx}

unlock :: Scope -> Scope
unlock sc = sc{mode = Inductive}

emptyScope :: Mode -> Scope
emptyScope m = Scope 0 BwdNil m

-- Anonymous entries are internal Core parameters, invisible to source lookup.
binderName :: AbsEntry -> Name
binderName (Named x) = x
binderName Anonymous = "x"

scopeLocals :: Scope -> V.Locals
scopeLocals sc = foldl (\vs (_, b) -> V.LSnoc vs b.value) V.LNil (toList sc.ctx)

instance HasShape Scope where
  shape :: Scope -> CtxShape
  shape sc = CtxShape sc.len (fmap (binderName . fst) sc.ctx)

extendScope :: AbsEntry -> BindingRole -> V.El N -> V.Ty N -> Mode -> Scope -> Scope
extendScope name role value typ mode scope =
  scope
    { len = scope.len + 1
    , ctx = scope.ctx :> (name, ScopeEntry value typ mode role)
    }

bind :: Name -> V.Ty N -> Mode -> Scope -> Scope
bind x a m sc =
  extendScope (Named x) (ParameterBinding m) (V.local (FId sc.len) a) a m sc

bindMany :: [Name] -> V.Ty N -> Mode -> Scope -> Scope
bindMany xs a m sc = foldl (\env x -> bind x a m env) sc xs

let_ :: Name -> V.El N -> V.Ty N -> Mode -> Scope -> Scope
let_ x = extendScope (Named x) DefinitionBinding

withBound :: Name -> V.Ty N -> Mode -> Scope -> (V.El N -> Scope -> a) -> a
withBound x a m sc body = do
  let v = V.local (FId sc.len) a
  body v (bind x a m sc)

instance Lookup Scope Name (El N, V.Ty N, Mode) where
  lookup sc x = go 0 sc.ctx
   where
    go _ BwdNil = Nothing
    go i (rest :> (Named y, b))
      | x == y = Just (localVar (BId i) b.value, b.typ, b.bindingMode)
      | otherwise = go (i + 1) rest
    go i (rest :> (Anonymous, _)) = go (i + 1) rest

-- * Target

data Target :: Case -> Type where
  TargetAnonymous :: Target N
  TargetNamed :: V.BareNeutral -> Target D

projTarget :: Level -> Target c -> Name -> Target c
projTarget _ TargetAnonymous _ = TargetAnonymous
projTarget l (TargetNamed n) x = TargetNamed n{BN.spine = V.Proj l n.spine x}

appTarget :: FunctionVariant -> Target c -> V.El N -> Target c
appTarget _ TargetAnonymous _ = TargetAnonymous
appTarget fv (TargetNamed n) v = TargetNamed n{BN.spine = V.App fv n.spine v}

reflectTarget :: Target c -> V.Ty N -> V.Evaluation V.El c -> V.El N
reflectTarget TargetAnonymous _ v = v
reflectTarget (TargetNamed n) t v = V.reflect n.head n.spine t (Just v)

-- * Full environment

data ElabEnv c = ElabEnv
  { target :: Target c
  , scope :: Scope
  , globals :: Globals
  , diagEnv :: DiagnosticEnv ElaboratorCode
  }

instance HasShape (ElabEnv c) where
  shape e = shape e.scope

emptyElabEnvFor :: DiagnosticEnv ElaboratorCode -> Globals -> Mode -> Name -> V.Ty N -> ElabEnv D
emptyElabEnvFor diagEnv globals m x ty = do
  let v = V.reflect (V.GlobalVar (V.namedGlobal x v)) V.Id ty Nothing
  ElabEnv
    { target = (TargetNamed (V.BareNeutral (V.GlobalVar (V.namedGlobal x v)) V.Id))
    , scope = emptyScope m
    , globals = globals
    , diagEnv = diagEnv
    }

emptyElabEnv :: DiagnosticEnv ElaboratorCode -> Globals -> Mode -> ElabEnv N
emptyElabEnv diagEnv globals m =
  ElabEnv
    { target = TargetAnonymous
    , scope = emptyScope m
    , globals = globals
    , diagEnv = diagEnv
    }
