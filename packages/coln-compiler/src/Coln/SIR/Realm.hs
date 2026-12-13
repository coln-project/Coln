-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.SIR.Realm where

import Coln.Common
import Coln.Core.Params
import Coln.SIR.Syntax
import Coln.FLIR.Law (LawVariant)

import Control.Monad.RWS.Strict
import Data.Map.Ordered qualified as OMap

data Materialization
  = Recomputed
  | Materialized
  deriving (Show, Eq)

newtype LogicalPrimaryKey = LogicalPrimaryKey Int
  deriving (Show, Eq)

data TableVariant pkey
  = Ground (Maybe pkey)
  | Cons
  | Union (Bwd Symbol)
  | View Materialization
  deriving (Show, Eq, Functor)

data Table = Table
  { tableVariant :: TableVariant LogicalPrimaryKey
  , columns :: [(Name, Shape)]
  }

data Rule = Rule
  { inCtx :: [(Name, Shape)]
  , antecedent :: [Prop]
  , consequent :: Atom
  }

data LawContextSide = Antecedent | Consequent

data Law = Law
  { ruleVariant :: LawVariant
  , inCtx :: [(Name, Shape)]
  , antecedent :: [Prop]
  , consequent :: [Prop]
  }

data Generator
  = GenTable Table
  | GenRule Rule
  | GenLaw Law

type Generators = OMap Symbol Generator

emptyGenerators :: Generators
emptyGenerators = OMap.empty

data Realm = Realm
  { generators :: Generators
  , auxillaries :: OMap Name (El Theory, TheoryShape)
  }

-- GeneratorWriter
--------------------------------------------------------------------------------

newtype GeneratorWriter a = GeneratorWriter
  { underlying :: RWS Path () Generators a }
  deriving (Functor, Applicative, Monad, MonadReader Path, MonadState Generators)

runGeneratorWriter :: GeneratorWriter a -> (a, Generators)
runGeneratorWriter action = do
  let (result, generators, _) = runRWS action.underlying BwdNil emptyGenerators
  (result, generators)

currentSymbol :: GeneratorWriter Symbol
currentSymbol = manglePath <$> ask

emitTable :: Table -> GeneratorWriter ()
emitTable t = do
  x <- currentSymbol
  modify (OMap.>| (x, GenTable t))

emitRule :: Rule -> GeneratorWriter ()
emitRule r = do
  x <- currentSymbol
  modify (OMap.>| (x, GenRule r))

emitLaw :: Law -> GeneratorWriter ()
emitLaw l = do
  x <- currentSymbol
  modify (OMap.>| (x, GenLaw l))

emitVariantOf :: Symbol -> GeneratorWriter ()
emitVariantOf s = do
  x <- currentSymbol
  modify $ \gs -> do
    let t = elemAt gs s
    let t' = case t of
          GenTable t -> case t.tableVariant of
            Union variants -> GenTable (t { tableVariant = Union (variants :> x) })
            _ -> panic "attempted to add a case to a non-union table"
          _ -> panic "attempted to add a case to a non-table"
    gs OMap.|> (s, t')
