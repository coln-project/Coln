-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT
{-# LANGUAGE TypeAbstractions #-}

module Coln.Elaborator.Rules.Record where

import Coln.Common
import Coln.Core
import Coln.Core.Evaluation (compileRecordType)
import Coln.Core.Syntax qualified as S
import Coln.Core.Value qualified as V
import Coln.Elaborator.Debug
import Coln.Elaborator.Judgment
import Coln.Elaborator.RecordDefinition (elaborateRecordDefinition)
import Control.Monad (unless)

data RecordDeclaration
  = FieldDeclaration {name :: [Name], typ :: Typ N}
  | MemberDefinition Span Name (Typ N) (Chk D)
  | RecordDebug DebugCommand

formation :: [RecordDeclaration] -> Typ D
formation declarations = Typ $ \e -> do
  let go _ level entries [] = pure $ S.RecordType level (toList entries)
      go scope level entries (FieldDeclaration names typ : rest) = do
        let path = case names of [] -> e.currentPath; name : _ -> e.currentPath :> name
            fieldEnv = e{scope = scope, currentPath = path, target = TargetAnonymous}
        ty <- typ.elab fieldEnv
        let scope' = bindMany names ty.val Conjunctive scope
        go scope' (maxLevel level (levelOf ty)) (entries :> S.Fields names ty.stx) rest
      go scope level entries (MemberDefinition sp name typ body : rest) = do
        let path = e.currentPath :> name
            memberEnv = e{scope = scope, currentPath = path, target = TargetAnonymous}
        ty <- typ.elab memberEnv
        (member, appliedHelper) <- elaborateRecordDefinition sp memberEnv (DefinitionId path) ty body
        let scope' = let_ name appliedHelper ty.val e.scope.mode scope
        go scope' level (entries :> S.Definition name e.scope.mode member) rest
      go scope level entries (RecordDebug command : rest) = do
        runDebug e{scope = scope, target = TargetAnonymous} command
        go scope level entries rest
  rt <- go e.scope (Level Set HUnit) BwdNil declarations
  pure $ M (S.Record rt) (V.Describe (V.Record (compileRecordType rt (scopeLocals e.scope))))

data FieldSetting c = FieldSetting
  { name :: Name
  , body :: Chk c
  , span :: Span
  }

intro :: (V.HasEvaluation c) => Span -> [FieldSetting c] -> Chk c
intro @c sp fieldSettings = Chk \e a -> do
  let goinner :: Level -> (Name, FieldSetting c) -> V.Ty N -> Elab (Name, El c, V.El N)
      goinner lvl (x, fs) fieldTy
        | fs.name == x = do
            let target' = projTarget lvl e.target x
            m <- fs.body.elab (e{target = target', currentPath = e.currentPath :> x}) fieldTy
            let v = reflectTarget target' fieldTy m.val
            pure (x, m, v)
        | otherwise = do
            let msg = "expected record field" <+> dpretty x <+> "got: " <+> dpretty fs.name
            failWith e.diagEnv fs.span MismatchedRecordField msg
      go :: Level -> V.Locals -> [V.RecordEntry] -> [FieldSetting c] -> Elab [(Name, El c)]
      go _ _ [] _ = pure []
      go lvl vs (V.Member _ _ member : rest) settings =
        go lvl (V.LSnoc vs (member vs).value) rest settings
      go lvl vs (V.Fields names fieldTyC : rest) settings = do
        let (groupSettings, restSettings) = splitAt (length names) settings
        let fieldTy = fieldTyC vs
        xmvs <- traverse (\n -> goinner lvl n fieldTy) (zip names groupSettings)
        let newvs = fmap (\(_, _, v) -> v) xmvs
        fields <- go lvl (V.LSnocChunk vs (fromList newvs)) rest restSettings
        let newxms = fmap (\(x, m, _) -> (x, m)) xmvs
        pure $ newxms ++ fields
  case V.behavior a of
    V.LikeRecord rt -> do
      let expectedLength = sum [length names | V.Fields names _ <- rt.entries]
      let givenLength = length fieldSettings
      unless (expectedLength == givenLength) $ do
        let msg = "expected" <+> pretty expectedLength <+> "fields, got: " <+> pretty givenLength
        failWith e.diagEnv sp WrongNumberOfRecordFields msg
      fields <- go rt.level rt.capture rt.entries fieldSettings
      pure $ cons rt.level (fromList fields)
    _ -> do
      let msg = "tried to check a record expression at a non-record type"
      failWith e.diagEnv sp CheckRecordAtNonRecordType msg

elim :: Span -> Syn N -> Name -> Syn N
elim sp projectee x = Syn \e -> do
  (ty, eprojectee) <- projectee.elab e
  case V.behavior ty of
    V.LikeRecord rt -> case V.lookupRecordMember rt eprojectee.val x of
      Nothing -> do
        let msg = "no such field" <+> dpretty x <+> "in type" <+> prtIn e ty
        failWith e.diagEnv sp NoSuchField msg
      Just (entry, memberType, value) -> do
        let term = case entry of
              V.Fields{} -> proj rt.level eprojectee x
              V.Member{} -> fromVEl e.scope.len value
        pure (memberType, term)
    _ -> do
      let msg = "tried to project from a value that was not of a record type"
      failWith e.diagEnv sp ProjectionOfNonRecord msg
