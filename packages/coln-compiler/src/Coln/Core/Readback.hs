-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.Core.Readback where

import Data.Vector.Strict qualified as Vector
import Prelude hiding (abs)

import Coln.Common
import Coln.Core.Params
import Coln.Core.Syntax qualified as S
import Coln.Core.Value qualified as V

type CtxLen = Int

class Readback a b | a -> b where
  readb :: CtxLen -> a -> b

instance Readback V.Head (S.El N) where
  readb n = \case
    V.LocalVar i -> S.LocalVar (reverseId n i)
    V.GlobalVar mg -> S.GlobalVar mg

instance Readback V.Spine (S.El N -> S.El N) where
  readb n = \case
    V.Id -> \t -> t
    V.App fv sp v -> \t -> S.App fv (readb n sp t) (readb n v)
    V.Proj l sp x -> \t -> S.Proj l (readb n sp t) x

instance Readback V.BareNeutral (S.El N) where
  readb n ne = readb n ne.spine $ readb n ne.head

instance Readback (V.Description V.El) (S.El D) where
  readb n = \case
    V.Describe v -> readb n v
    V.Become v -> S.Is (readb n v)
    V.BecomeWith f ->
      S.Is (readb (n + 1) (f (V.BareNeutral (V.LocalVar (FId n)) V.Id)))

readbClo :: (Readback (V.Evaluation a c) (b c)) => CtxLen -> V.Ty N -> V.Clo a c -> S.Abs b c
readbClo n dom = \case
  V.Clo x l f -> S.Abs (Named x) $ readb (n + 1) (f (V.LSnoc l $ V.local (FId n) dom))
  V.CloConst t -> S.Abs Anonymous $ readb n t

readbMultiClo :: (Readback (V.Evaluation a c) (b c)) => CtxLen -> V.Ty N -> V.MultiClo a c -> S.MultiAbs b c
readbMultiClo n dom (V.MultiClo xs l f) =
  S.MultiAbs xs $ readb (n + namedCount) (f (V.LSnocChunk l locals))
 where
  namedCount = length $ filter isNamedEntry xs
  locals = Vector.generate namedCount $ \i -> V.local (FId (n + i)) dom

instance (V.HasEvaluation c) => Readback (V.El c) (S.El c) where
  readb n = \case
    V.Neu ne -> readb n ne.spine $ readb n ne.head
    V.InitNeu ne -> readb n ne.spine $ readb n ne.name
    V.Code u a -> S.Code u (readb n a)
    V.Lam fv dom body -> S.Lam fv (readb n dom) $ case V.scase @c of
      SNominative -> readbClo n dom body
      SDescriptive -> readbClo n dom body
    V.Cons l d -> S.Cons l $ case V.scase @c of
      SNominative -> readb n <$> d
      SDescriptive -> readb n <$> d
    V.Lit l -> S.Lit l

instance Readback V.FunctionType (S.FunctionType S.Ty) where
  readb n f =
    S.FunctionType
      { S.variant = f.variant
      , S.dom = readb n f.dom
      , S.cod = readbMultiClo n f.dom f.cod
      }

instance Readback V.RecordType (S.RecordType S.El S.Ty) where
  readb n r = S.RecordType r.level (go n r.capture r.entries)
   where
    go _ _ [] = []
    go i locals (V.Fields names fieldTy : rest) =
      let ty = fieldTy locals
          fresh = Vector.generate (length names) $ \j -> V.local (FId (i + j)) ty
       in S.Fields names (readb i ty) : go (i + length names) (V.LSnocChunk locals fresh) rest
    go i locals (V.Member name mode member : rest) =
      let m = member locals
          entry = S.Definition name mode (S.RecordDefinition (readb i m.typ) (readb i m.body) (readb i m.value))
       in entry : go (i + 1) (V.LSnoc locals m.value) rest

instance Readback V.EqualityType (S.EqualityType S.El S.Ty) where
  readb n eq =
    S.EqualityType
      { S.at = readb n eq.at
      , S.lhs = readb n eq.lhs
      , S.rhs = readb n eq.rhs
      }

instance (V.HasEvaluation c) => Readback (V.Ty c) (S.Ty c) where
  readb n = \case
    V.U u -> S.U u
    V.Decode ne -> S.Decode ne.universe $ readb n ne.spine $ readb n ne.head
    V.InitDecode ne -> S.Decode TheoryU $ readb n ne.spine $ readb n ne.name
    V.Function f -> S.Function $ readb n f
    V.Record r -> S.Record $ readb n r
    V.Eq eq -> S.Eq $ readb n eq
    V.BuiltinTy b -> S.BuiltinTy b

instance Readback V.TypeBehavior S.TypeBehavior where
  readb n = \case
    V.LikeU u -> S.LikeU u
    V.LikeRecord rt -> S.LikeRecord $ readb n rt
    V.LikeFunction ft -> S.LikeFunction $ readb n ft
    V.LikeInductive ne -> S.LikeInductive $ readb n ne.spine $ readb n ne.name
    V.LikeBuiltinTy bt -> S.LikeBuiltinTy bt
    V.NoRules -> S.NoRules
