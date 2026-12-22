-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.SIR.Syntax where

import Coln.Common
import Coln.Core.Params
import Coln.FLIR (ValType)
import Coln.MIR.Params

data El :: MLevel -> Type where
  LiftEl :: El Set -> El Theory
  Var :: BId -> El Set
  Lookup :: Symbol -> [El Set] -> Shape -> El Set
  Proj :: El Set -> Name -> El Set
  SelectRowId :: SUniverse Set Theory -> Symbol -> [El Set] -> El Theory
  SelectLast :: SUniverse Set Theory -> Symbol -> [El Set] -> Shape -> El Theory
  Lam :: Query -> Abs (El Theory) -> El Theory
  Bundle :: Dict (El l) -> El l
  Lit :: Literal -> El Set
  Erased :: El Set

data Atom = Atom
  { table :: Symbol
  , rowId :: El Set
  , args :: [El Set]
  }

data Prop
  = PAtom Atom
  | PAnd (Dict Prop)
  | PEq Shape (El Set) (El Set)

data Shape
  = Tuple (Dict Shape)
  | Scalar ValType
  | Unstored

shapeSize :: Shape -> Int
shapeSize = \case
  Tuple ds -> sum $ shapeSize <$> toList ds.values
  Scalar _ -> 1
  Unstored -> 0

trueProp :: Prop
trueProp = PAnd (fromList [])

data Abs a
  = Abs (Maybe Name) a
  | AbsConst a

data Query = Query
  { shape :: Shape
  , pred :: Abs Prop
  }

data TheoryShape
  = LiftTy Shape
  | Function Name Shape TheoryShape
  | Record (Dict TheoryShape)
  | ViewU (SUniverse Set Theory) Shape
  | BaseU Providence (SUniverse Set Theory) Shape
