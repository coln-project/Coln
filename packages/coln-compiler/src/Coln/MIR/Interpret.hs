-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT
{-# LANGUAGE QuantifiedConstraints #-}
{-# LANGUAGE TypeAbstractions #-}

module Coln.MIR.Interpret where

import Prelude hiding (lookup)

import Coln.Common
import Coln.Core.Params
import Coln.Core.Syntax qualified as S
import Coln.Core.Value (MemoedGlobal (identity))
import Coln.MIR.Params
import Coln.MIR.Value qualified as V
import Data.Map.Ordered qualified as OMap

class Interp (a :: Case -> Type) (f :: Case -> MLevel -> Type) | a -> f where
  interp :: (V.HasEvaluation c) => V.Globals -> V.Locals -> a c -> Match SMLevel (V.Evaluation f c)

interpAt :: (Interp a b, forall c'. LevelCoerce (b c'), V.HasEvaluation c) => SMLevel l -> V.Globals -> V.Locals -> a c -> V.Evaluation b c l
interpAt l0 g e t = case interp g e t of
  Pair l1 v -> V.emap (levelCoerce l1 l0) v

-- Should this also be "compile"?

instance Interp S.El V.El where
  interp @c g e = \case
    S.LocalVar i -> elemAt e i
    S.GlobalVar mg -> case lookup g mg.identity of
      Just v -> v
      Nothing -> panic $ "no such global variable " ++ show mg.identity ++ " in " ++ show (fst <$> OMap.assocs g)
    S.Code u a -> withUniverse u $ \su -> do
      let (l0, l1) = (sDecodesInto su, sCodesInto su)
      case V.scase @c of
        SNominative -> Pair l1 (V.Code su $ interpAt l0 g e a)
        SDescriptive -> case interpAt l0 g e a of
          V.Become a' -> Pair l1 (V.Become $ V.Code su a')
          V.Describe a' -> case a' of
            V.LiftTy x _ -> case x of
              LTheoryTop -> case su of {}
    S.Lam fv dom abs -> withFunctionVariant fv.mlevel $ \sfv -> do
      let (d, c) = (sDom sfv, sCod sfv)
      let clo = case abs of
            S.Abs (Named x) body -> V.Clo x (\v -> interpAt c g (e :> Pair d v) body)
            S.Abs Anonymous body -> V.CloConst (interpAt c g e body)
      Pair c (V.epure $ V.Lam sfv (interpAt d g e dom) clo)
    S.App fv t0 t1 -> withFunctionVariant fv.mlevel $ \sfv -> do
      let (d, c) = (sDom sfv, sCod sfv)
      Pair c (V.app sfv (interpAt c g e t0) (interpAt d g e t1))
    S.Cons l fields -> withLevel l.mlevel $ \sl -> do
      let fields' = interpAt sl g e <$> fields
      Pair sl (V.epure $ V.Cons fields')
    S.Proj l t0 x -> withLevel l.mlevel $ \sl -> do
      let v = interpAt sl g e t0
      Pair sl (V.proj v x)
    S.Init a -> Pair STheory $ V.Describe $ V.Init (interpAt STheory g e a)
    S.Lit l -> Pair SSet (V.Lit l)
    S.Is t -> case interp g e t of
      Pair l v -> Pair l (V.Become v)

instance Interp S.Ty V.Ty where
  interp g e = \case
    S.U u -> withUniverse u $ \su -> Pair (sCodesInto su) (V.U su)
    S.Decode u t -> withUniverse u $ \su ->
      Pair (sDecodesInto su) (V.decode su (interpAt (sCodesInto su) g e t))
    S.Function ft -> withFunctionVariant ft.variant.mlevel $ \sfv -> do
      let (d, c) = (sDom sfv, sCod sfv)
      let dom = interpAt d g e ft.dom
      let variant = SFunctionVariant sfv ft.variant.hlevel
      let go ls [] = interpAt c g ls ft.cod.body
          go ls (binding : rest) =
            let cod = case binding of
                  Named x -> V.Clo x (\v -> go (ls :> Pair d v) rest)
                  Anonymous -> V.CloConst (go ls rest)
             in V.Function (V.FunctionType variant dom cod)
      Pair c (go e ft.cod.bindings)
    S.Record rt -> case interpRecordType g e rt of
      Pair level ty -> Pair level (V.Become ty)
    S.Eq et -> do
      let at = interpAt SSet g e et.at
      let (lhs, rhs) = (interpAt SSet g e et.lhs, interpAt SSet g e et.rhs)
      Pair SSet $ V.Eq at lhs rhs
    S.BuiltinTy t -> do
      Pair SSet $ V.BuiltinTy t
    S.IsTy t -> case interp g e t of
      Pair l v -> Pair l (V.Become v)

interpRecordType :: V.Globals -> V.Locals -> S.RecordType S.El S.Ty -> Match SMLevel (V.Ty N)
interpRecordType g e rt = withLevel rt.level.mlevel $ \sl -> do
  let dropSlots :: Int -> Bwd a -> Bwd a
      dropSlots 0 vs = vs
      dropSlots n (vs :> _) = dropSlots (n - 1) vs
      dropSlots _ BwdNil = panic "missing record slots"

      expandGroup _ [] = []
      expandGroup fieldTy (x : xs) = (x, fieldTy) : expandGroup (fieldTy . dropSlots 1) xs

      -- V.RecordType closures are only handed the actually stored
      -- fields. We have to rebuild the Core scope by inserting
      -- the definitions between those fields.
      entries _ [] = []
      entries rebuild (S.Definition _ _ member : rest) =
        entries (\vs -> let locals = rebuild vs in locals :> interp g locals member.helperApplication) rest
      entries rebuild (S.Fields names ty : rest) =
        expandGroup (\vs -> interpAt sl g (rebuild vs) ty) names
          ++ entries
            ( \vs ->
                let count = length names
                    base = rebuild (dropSlots count vs)
                    values = [elemAt vs (BId i) | i <- reverse [0 .. count - 1]]
                 in foldl (:>) base values
            )
            rest

      fieldTypes = fromList (entries id rt.entries)
  let rt' = V.RecordType rt.level.hlevel e fieldTypes
  Pair sl (V.Record rt')
