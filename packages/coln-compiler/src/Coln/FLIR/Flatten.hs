-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.FLIR.Flatten where

import Coln.Common
import Coln.Core.Params
import Coln.FLIR qualified as V
import Coln.SIR.Realm qualified as S
import Coln.SIR.Syntax qualified as S
import SExp.Datum qualified as V

import Control.Monad (forM)
import Control.Monad.State
import Data.DList (DList)
import Data.DList qualified as DList
import Data.Set qualified as Set

data Terms
  = Scalar V.Term
  | Bundle (Dict Terms)
  | Erased

asVarName :: Path -> V.LocalName
asVarName p = (manglePath p).content

proj :: Terms -> Name -> Terms
proj (Bundle fields) x = elemAt fields x
proj Erased _ = Erased
proj (Scalar _) _ = panic "tried to project from non-extern scalar"

concatTerms :: [Terms] -> [V.Term]
concatTerms vs = toList $ go vs BwdNil
 where
  go [] vs' = vs'
  go (Scalar v : rest) vs' = go rest (vs' :> v)
  go (Bundle d : rest) vs' = go rest (go (toList d.values) vs')
  go (Erased : rest) vs' = go rest vs'

type ConjBuilder = DList V.Prop

single :: V.Prop -> ConjBuilder
single = DList.singleton

buildConj :: ConjBuilder -> V.Conjunction
buildConj = V.Conjunction . DList.toList

data AuxilaryVars = AuxilaryVars
  { vars :: Bwd V.Binding
  , numVars :: Int
  , props :: ConjBuilder
  , usedRoots :: Set.Set Name
  }

newtype FlatM a = FlatM {unFlatM :: State AuxilaryVars a}
  deriving (Functor, Applicative, Monad, MonadState AuxilaryVars)

runFlatM :: FlatM a -> (a, [V.Binding], ConjBuilder)
runFlatM action = do
  let (x, aux) = runState action.unFlatM (AuxilaryVars BwdNil 0 mempty Set.empty)
  (x, toList aux.vars, aux.props)

freshAt :: Path -> S.Shape -> FlatM Terms
freshAt p = \case
  S.Scalar t -> do
    aux <- get
    let i = aux.numVars
    put $ aux{vars = (aux.vars :> V.Binding (asVarName p) t), numVars = (i + 1)}
    pure $ Scalar $ V.Var $ V.Id i
  S.Tuple fields -> do
    fields' <- forM (toList fields) $ \(x, sh) -> freshAt (p :> x) sh
    pure $ Bundle $ withHead fields fields'
  S.Unstored -> pure Erased

fresh :: Maybe Name -> S.Shape -> FlatM Terms
fresh mx sh = do
  aux <- get
  let x = case mx of
        Just x -> freshenFor aux.usedRoots x
        Nothing -> freshNameFor aux.usedRoots
  put $ aux{usedRoots = Set.insert x aux.usedRoots}
  freshAt (BwdNil :> x) sh

getScalar :: Terms -> V.Term
getScalar (Scalar v) = v
getScalar _ = panic "tried to get leaf value of non-leaf"

asAtomHead :: Terms -> Maybe V.Term
asAtomHead (Scalar v) = Just v
asAtomHead Erased = Nothing
asAtomHead _ = panic "tried to get leaf value of non-leaf"

type Locals = Bwd Terms

absName :: S.Abs a -> Maybe Name
absName (S.Abs mx _) = mx
absName (S.AbsConst _) = Nothing

assert :: ConjBuilder -> FlatM ()
assert ps = modify (\aux -> aux{props = aux.props <> ps})

class Flatten a b | a -> b where
  flatten :: Locals -> a -> FlatM b

app :: (Flatten a b) => Locals -> S.Abs a -> Terms -> FlatM b
app l (S.Abs _ body) v = flatten (l :> v) body
app l (S.AbsConst body) _ = flatten l body

instance Flatten (S.El Set) Terms where
  flatten l = \case
    S.Var i -> pure $ elemAt l i
    S.Lookup tn args shape -> do
      v <- fresh Nothing shape
      args' <- traverse (flatten l) args
      assert $ single $ V.Atomic $ V.Atom tn Nothing (concatTerms (args' ++ [v]))
      pure v
    S.Proj t x -> do
      v <- flatten l t
      pure $ proj v x
    S.Bundle fields -> do
      fields' <- forM (toList fields) $ \(_, t) -> flatten l t
      pure $ Bundle $ withHead fields fields'
    S.Lit l -> pure $ Scalar $ V.LitPrim l
    S.Erased -> pure Erased

equate :: S.Shape -> Terms -> Terms -> ConjBuilder
equate (S.Scalar ty) v0 v1 = single $ V.Equality $ V.Equation ty (getScalar v0) (getScalar v1)
equate (S.Tuple fs) v0 v1 =
  mconcat [equate t (proj v0 x) (proj v1 x) | (x, t) <- toList fs]
equate S.Unstored _ _ = mempty

instance Flatten S.Atom V.Atom where
  flatten l (S.Atom tn t args) = do
    mv <- asAtomHead <$> flatten l t
    argvs <- traverse (flatten l) args
    pure (V.Atom tn mv (concatTerms argvs))

instance Flatten S.Prop ConjBuilder where
  flatten l = \case
    S.PAtom a -> single . V.Atomic <$> flatten l a
    S.PAnd ps -> mconcat <$> traverse (flatten l) (toList ps.values)
    S.PEq sh t0 t1 -> do
      v0 <- flatten l t0
      v1 <- flatten l t1
      pure $ equate sh v0 v1

instance Flatten [S.Prop] ConjBuilder where
  flatten l ps = mconcat <$> mapM (flatten l) ps

flattenColumn :: Path -> S.Shape -> [V.Binding]
flattenColumn p = \case
  S.Scalar t -> [V.Binding (asVarName p) t]
  S.Tuple d -> concat [flattenColumn (p :> x) t | (x, t) <- toList d]
  S.Unstored -> []

flattenColumns :: [(Name, S.Shape)] -> [V.Binding]
flattenColumns = concat . fmap (\(x, sh) -> flattenColumn (BwdNil :> x) sh)

flattenPrimaryKey :: [S.Shape] -> S.LogicalPrimaryKey -> V.PrimaryKey
flattenPrimaryKey shapes (S.LogicalPrimaryKey n) =
  V.PrimaryKey $ sum [S.shapeSize sh | sh <- take n shapes]

flattenTableVariant :: [S.Shape] -> S.TableVariant S.LogicalPrimaryKey -> V.TableVariant
flattenTableVariant shapes = \case
  S.Ground pkey -> V.Ground (fmap (flattenPrimaryKey shapes) pkey)
  S.View _ -> V.View
  S.Cons -> V.Cons
  S.Union variants -> V.Union (toList variants)

flattenTable :: S.Table -> V.TableSpec
flattenTable t =
  V.TableSpec
    { V.variant = flattenTableVariant (snd <$> t.columns) t.tableVariant
    , V.columns = flattenColumns t.columns
    }

bindTele :: Locals -> [(Name, S.Shape)] -> FlatM Locals
bindTele l [] = pure l
bindTele l ((x, a) : rest) = do
  v <- fresh (Just x) a
  bindTele (l :> v) rest

flattenLaw :: S.Law -> V.Law
flattenLaw r = do
  let ((ante, cons), vars, ps) = runFlatM $ do
        vs <- bindTele BwdNil r.inCtx
        ante <- flatten vs r.antecedent
        cons <- flatten vs r.consequent
        pure (ante, cons)
  let (ruleAnte, ruleCons) = (ps <> ante, cons)
  V.Law
    { V.variant = r.ruleVariant
    , V.context = vars
    , V.antecedent = buildConj ruleAnte
    , V.consequent = buildConj ruleCons
    }

flattenRule :: S.Rule -> V.Rule
flattenRule r = do
  let ((ante, cons), vars, ps) = runFlatM $ do
        vs <- bindTele BwdNil r.inCtx
        ante <- flatten vs r.antecedent
        cons <- flatten vs r.consequent
        pure (ante, cons)
  V.Rule
    { V.context = vars
    , V.antecedent = buildConj (ps <> ante)
    , V.consequent = cons
    }

flattenGenerator :: S.Generator -> V.DeclarationBody
flattenGenerator = \case
  S.GenTable t -> V.DeclareTable $ flattenTable t
  S.GenRule r -> V.DeclareRule $ flattenRule r
  S.GenLaw l -> V.DeclareLaw $ flattenLaw l
