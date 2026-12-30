-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.Elaborator.RecordDefinition (
  elaborateRecordDefinition,
)
where

import Coln.Common
import Coln.Core.Evaluation (eval)
import Coln.Core.Memoed qualified as M
import Coln.Core.Params
import Coln.Core.Readback (readb)
import Coln.Core.Syntax qualified as S
import Coln.Core.Value qualified as V
import Coln.Elaborator.Diagnostics (ElaboratorCode (FunctionDomainTooLarge))
import Coln.Elaborator.Environment
import Coln.Elaborator.Judgment (Chk (..), Elab, emitHelper)

data HelperParameter = HelperParameter
  { binder :: AbsEntry
  , domain :: S.Ty N
  , argument :: V.El N
  }

-- Definitions occupy slots in the environment so references to them
-- work when evaluating the type and body, but do not become arguments
-- to the helper. E.g., for the scope [A : Set, def B := A, x : B],
-- the rebuilt locals are [A, A, x], but the helper only binds
-- [A, x : A].
rebuildLocals :: Scope -> (V.Locals, [HelperParameter])
rebuildLocals scope = go 0 0 V.LNil (toList scope.ctx)
 where
  go _ _ sc [] = (sc, [])
  go sourceDepth helperDepth sc ((binding, entry) : rest) = case entry.role of
    ParameterBinding _ ->
      let translatedDomain = eval sc (readb sourceDepth entry.typ)
          fresh = V.local (FId helperDepth) translatedDomain
          parameter =
            HelperParameter
              { binder = binding
              , domain = readb helperDepth translatedDomain
              , argument = entry.value
              }
          (locals, parameters) = go (sourceDepth + 1) (helperDepth + 1) (V.LSnoc sc fresh) rest
       in (locals, parameter : parameters)
    DefinitionBinding ->
      let value = eval sc (readb sourceDepth entry.value)
       in go (sourceDepth + 1) helperDepth (V.LSnoc sc value) rest

functionVariantsFor :: Level -> Scope -> Either AbsEntry [FunctionVariant]
functionVariantsFor resultLevel scope = go resultLevel [] scope.ctx
 where
  go _ vs BwdNil = Right vs
  go codLevel vs (rest :> (x, entry)) =
    case entry.role of
      DefinitionBinding -> go codLevel vs rest
      ParameterBinding mode ->
        case functionVariantFor mode (levelOf entry.typ) codLevel of
          Nothing -> Left x
          Just variant -> go (levelOf variant) (variant : vs) rest

elaborateRecordDefinition :: Span -> ElabEnv N -> DefinitionId -> M.Ty N -> Chk D -> Elab (S.RecordDefinition S.El S.Ty, V.El N)
elaborateRecordDefinition sp e helperId ty body = do
  variants <- case functionVariantsFor (levelOf ty.val) e.scope of
    Right vs -> pure vs
    Left binding -> do
      let msg = "cannot capture binding" <+> dpretty (binderName binding) <+> "in a record definition: higher-order theories are not supported"
      failWith e.diagEnv sp FunctionDomainTooLarge msg

  let (rebuiltLocals, params) = rebuildLocals e.scope
      args = zip variants params

  let rebuiltType = readb (length args) (eval rebuiltLocals ty.stx)
      doAbsType (variant, param) codomain = S.Function $ S.FunctionType variant param.domain (S.MultiAbs [param.binder] codomain)
      closedType = foldr doAbsType rebuiltType args

  -- Give the RHS a nominal target before the helper has a body.
  let helperType = eval V.LNil closedType
      head = V.GlobalVar (V.MemoedGlobal helperId opaqueHelper)
      opaqueHelper = V.reflect head V.Id helperType Nothing
      target = TargetNamed (V.BareNeutral head V.Id)
      appliedTarget = foldl (\f (variant, param) -> appTarget variant f param.argument) target args

  rhs <- body.elab e{target = appliedTarget} ty.val

  let rebuiltBody = readb (length args) (eval rebuiltLocals rhs.stx)
      doAbsBody (variant, param) body = S.Lam variant param.domain (S.Abs param.binder body)
      closedBody = foldr doAbsBody rebuiltBody args

  emitHelper helperId (S.ClosedDefinition closedType closedBody)

  let helperVar =
        V.reflect
          (V.GlobalVar (V.MemoedGlobal helperId helperVar))
          V.Id
          helperType
          (Just (eval V.LNil closedBody))
      appliedHelper = foldl (\f (variant, param) -> V.app variant f param.argument) helperVar args
      member =
        S.RecordDefinition
          { typ = ty.stx
          , rhs = rhs.stx
          , helperApplication = readb e.scope.len appliedHelper
          }
  pure (member, appliedHelper)
