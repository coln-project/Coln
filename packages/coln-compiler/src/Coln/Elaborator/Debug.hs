-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.Elaborator.Debug where

import Coln.Common
import Coln.Core
import Coln.Core.Value qualified as V
import Coln.Elaborator.Judgment

data DebugCommand
  = ShowType Span (Syn N)
  | ShowTypeBehavior Span (Syn N)
  | ShowLevel Span (Typ N)
  | Expand Span (Syn N)
  | AssertEq Span (Syn N) (Syn N)

runDebug :: ElabEnv N -> DebugCommand -> Elab ()
runDebug e (ShowType sp s) = do
  (a, m) <- s.elab e
  report e.diagEnv sp DebugMisc ("value" <+> prtIn e m.val <+> "has type" <+> prtIn e a)
runDebug e (ShowTypeBehavior sp s) = do
  (a, m) <- s.elab e
  report e.diagEnv sp DebugMisc ("value" <+> prtIn e m.val <+> "has type" <+> prtIn e a <+> "with behavior" <+> prtIn e (V.behavior a))
runDebug e (ShowLevel sp s) = do
  ty <- s.elab e
  report e.diagEnv sp DebugMisc ("type" <+> prtIn e ty <+> "has level" <+> (pretty $ show $ levelOf ty))
runDebug e (Expand sp s) = do
  (_, m) <- s.elab e
  report e.diagEnv sp DebugMisc ("expands to:" <+> prtIn e (canon m.val))
runDebug e (AssertEq sp lhs rhs) = do
  (lhsType, left) <- lhs.elab e
  (rhsType, right) <- rhs.elab e
  let context = shape e
  case defEq context lhsType rhsType >> defEq context left.val right.val of
    Right () -> pure ()
    Left err ->
      failWithNote e.diagEnv sp ConversionAssertionFailed "conversion assertion failed" (Just (dpretty err))
