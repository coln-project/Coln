-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.Elaborator.Rules.Variable where

import Prettyprinter
import Prelude hiding (lookup)

import Coln.Common
import Coln.Core
import Coln.Elaborator.Diagnostics
import Coln.Elaborator.Environment
import Coln.Elaborator.Judgment
import Control.Monad.State.Strict (gets)

find :: Span -> Name -> Syn N
find sp x = Syn \e -> do
  (ty, tm, m) <- case lookup e.scope x of
    Just (tm, ty, m) -> pure (ty, tm, m)
    Nothing -> do
      definition <- gets (`lookup` x)
      case definition of
        Just ge -> pure (ge.ty, globalVar x ge.reflected, ge.mode)
        Nothing -> do
          let msg = "no such variable" <+> dpretty x <+> "in scope"
          failWith e.diagEnv sp VariableNotInScope msg
  case (m, e.scope.mode) of
    (Inductive, Conjunctive) -> do
      let msg = "cannot use inductively bound variable in a conjunctive context"
      failWith e.diagEnv sp InductiveInConjunctive msg
    _ -> pure (ty, tm)
