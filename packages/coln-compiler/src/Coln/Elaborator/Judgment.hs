-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT
{-# LANGUAGE TypeAbstractions #-}

module Coln.Elaborator.Judgment (
  module Coln.Elaborator.Diagnostics,
  module Coln.Elaborator.Environment,
  Elab,
  runElab,
  execElab,
  emitHelper,
  Typ (..),
  Syn (..),
  Chk (..),
  Judgment (..),
  useIs,
)
where

import Coln.Core.Syntax qualified as S
import Control.Monad.State.Strict (StateT, execStateT, modify', runStateT)
import Data.Map.Strict qualified as Map

import Coln.Common
import Coln.Core
import Coln.Core.Memoed qualified as M
import Coln.Core.Value qualified as V
import Coln.Elaborator.Diagnostics
import Coln.Elaborator.Environment

type Elab = StateT Globals IO

runElab :: Elab a -> Globals -> IO (a, Globals)
runElab = runStateT

execElab :: Elab a -> Globals -> IO Globals
execElab = execStateT

emitHelper :: DefinitionId -> S.ClosedDefinition -> Elab ()
emitHelper identity helper = modify' (\g -> g{declarations = Map.insert identity helper g.declarations})

newtype Typ c = Typ {elab :: ElabEnv c -> Elab (M.Ty c)}

newtype Syn c = Syn {elab :: ElabEnv c -> Elab (V.Ty N, M.El c)}

newtype Chk c = Chk {elab :: ElabEnv c -> V.Ty N -> Elab (M.El c)}

data Judgment c where
  FromTyp :: Typ c -> Judgment c
  FromSyn :: Syn c -> Judgment c
  FromChk :: DDoc -> Chk c -> Judgment c

useIs :: (V.HasEvaluation c, Functor f) => (ElabEnv N -> f (M.El N)) -> ElabEnv c -> f (M.El c)
useIs @c f e = fmap change $ f e{target = TargetAnonymous}
 where
  change = case V.scase @c of
    SNominative -> id
    SDescriptive -> M.is

annotate :: Typ N -> Chk c -> Syn c
annotate t c = Syn \e -> do
  a <- t.elab (e{target = TargetAnonymous})
  m <- c.elab e a.val
  pure (a.val, m)
