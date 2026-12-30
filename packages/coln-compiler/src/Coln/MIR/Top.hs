-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.MIR.Top where

import Data.Map.Ordered qualified as OMap

import Coln.Common
import Coln.Core.Globals qualified as Core
import Coln.Core.Params
import Coln.Core.Syntax qualified as S
import Coln.MIR.Interpret
import Coln.MIR.Layout
import Coln.MIR.Memoed qualified as M
import Coln.MIR.Params (LevelCoerce (levelCoerce), SMLevel (..))
import Coln.MIR.Realm as MIR
import Coln.MIR.Value qualified as V

descriptionToNominative :: V.Description V.El l -> V.El N l
descriptionToNominative = \case
  V.Describe v -> toNominative v
  V.Become v -> v

toNominative :: V.El D l -> V.El N l
toNominative = \case
  V.LiftEl l v -> V.LiftEl l (toNominative v)
  V.Init _ -> panic "init not allowed in globals"
  V.Lam fv a clo -> do
    let clo' = case clo of
          V.Clo x f -> V.Clo x (descriptionToNominative . f)
          V.CloConst v -> V.CloConst (descriptionToNominative v)
    V.Lam fv a clo'
  V.Cons fields -> V.Cons $ descriptionToNominative <$> fields

interpGlobals :: Core.Globals -> V.Globals
interpGlobals g = globals
 where
  globals = fmap (interpret . Core.globalBody) g.entries
  interpret body = case interp globals BwdNil body of
    Pair level value -> Pair level (descriptionToNominative value)

coreToMIR :: V.Globals -> Core.Realm -> MIR.Realm
coreToMIR g (Core.Realm sig) = case interpRecordType g BwdNil sig of
  Pair rootLevel rootTy -> do
    let rootTyAsThy = levelCoerce rootLevel STheory rootTy
        (rootgens, rootbody) = layoutTop rootTyAsThy
        rootValue = levelCoerce STheory rootLevel rootbody.val

        go _ [] = []
        go locals (S.Fields names _ : rest) =
          go (foldl (\vs x -> vs :> Pair rootLevel (V.proj rootValue x)) locals names) rest
        go locals (S.Definition x _ member : rest) =
          case interp g locals member.typ of
            -- Top-level helpers can be used by later members without becoming outputs.
            Pair STop _ -> go (locals :> interp g locals member.helperApplication) rest
            Pair level ty ->
              let rhs = interpAt STheory g locals member.rhs
                  (gens, body) = declareEvaluation (BwdNil :> "init" :> x) emptyScope rhs
                  def = RealmDefinition body (levelCoerce level STheory ty)
               in (x, (gens, def)) : go (locals :> Pair STheory body.val) rest

        definitions = go BwdNil sig.entries
        initgens = fromList (map (fmap fst) definitions)
        realmDefs = OMap.fromList (map (fmap snd) definitions)
    MIR.Realm
      { root = rootbody.val
      , rootType = rootTyAsThy
      , generators = Node $ fromList [("root", rootgens), ("init", Node initgens)]
      , realmDefinitions = realmDefs
      }
