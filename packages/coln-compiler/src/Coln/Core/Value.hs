-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.Core.Value where

import Data.Vector.Strict qualified as Vector

import Coln.Common
import Coln.Core.Params

class DebugVal a where
  debugVal :: a -> String

-- Locals
--------------------------------------------------------------------------------

data Locals = LNil | LSnoc Locals (El N) | LSnocChunk Locals (Vector (El N))

instance ElemAt Locals BId (El N) where
  elemAt LNil _ = panic "no such index"
  elemAt (LSnoc e v) i
    | i == 0 = v
    | otherwise = elemAt e (i - 1)
  elemAt (LSnocChunk e vs) (BId i)
    | i < Vector.length vs = vs Vector.! (Vector.length vs - i - 1)
    | otherwise = elemAt e (BId (i - Vector.length vs))

-- Evaluations
--------------------------------------------------------------------------------

type family Evaluation (f :: Case -> Type) (c :: Case) = r | r -> c f where
  Evaluation f N = f N
  Evaluation f D = Description f

data Description :: (Case -> Type) -> Type where
  Describe :: f D -> Description f
  Become :: f N -> Description f
  BecomeWith :: (BareNeutral -> f N) -> Description f

class HasEvaluation (c :: Case) where
  epure :: a c -> Evaluation a c
  emap :: (forall c'. (HasEvaluation c') => a c' -> b c') -> Evaluation a c -> Evaluation b c
  ebind :: (forall c'. (HasEvaluation c') => a c' -> Evaluation b c') -> Evaluation a c -> Evaluation b c
  scase :: SCase c

instance HasEvaluation N where
  epure = id
  emap f = f
  ebind f = f
  scase = SNominative

instance HasEvaluation D where
  epure = Describe
  emap f (Describe x) = Describe (f x)
  emap f (Become x) = Become (f x)
  emap f (BecomeWith g) = BecomeWith (f . g)
  ebind f (Describe x) = f x
  ebind f (Become x) = Become (f x)
  ebind f (BecomeWith g) = BecomeWith (f . g)
  scase = SDescriptive

-- Abstractions
--------------------------------------------------------------------------------

data Clo (f :: Case -> Type) (c :: Case)
  = Clo Name Locals (Locals -> (Evaluation f c))
  | CloConst (Evaluation f c)

appClo :: Clo f c -> El N -> Evaluation f c
appClo (Clo _ locals body) v = body (LSnoc locals v)
appClo (CloConst body) _ = body

data MultiClo (f :: Case -> Type) (c :: Case)
  = MultiClo [AbsEntry] Locals (Locals -> Evaluation f c)

-- Neutrals
--------------------------------------------------------------------------------

data Spine
  = Id
  | App FunctionVariant Spine (El N)
  | Proj Level Spine Name

composeSpines :: Spine -> Spine -> Spine
composeSpines s Id = s
composeSpines s (App fv s' v) = App fv (composeSpines s s') v
composeSpines s (Proj l s' x) = Proj l (composeSpines s s') x

-- Syntax and semantic heads share the cached declaration reference.
data MemoedGlobal = MemoedGlobal
  { identity :: DeclarationId
  , value :: ~(El N)
  }

instance Show MemoedGlobal where
  show mg = show mg.identity

namedGlobal :: Name -> El N -> MemoedGlobal
namedGlobal name = MemoedGlobal (DeclarationId (BwdNil :> name))

data Head
  = LocalVar FId
  | GlobalVar MemoedGlobal

data Expansion
  = IntoCons (Dict (El N))
  | NotApplicable

data Neutral = Neutral
  { head :: Head
  , spine :: Spine
  , ty :: ~(Ty N)
  , expansion :: ~Expansion
  , description :: ~(Maybe (El D))
  }

unwrap :: Expansion -> Dict (El N)
unwrap (IntoCons d) = d
unwrap NotApplicable = panic "neutral of record type was never expanded"

expandRecord :: RecordType -> Head -> Spine -> Maybe (El D) -> Dict (El N)
expandRecord recordType head spine desc = do
  let go :: Locals -> [([Name], Locals -> Ty N)] -> [(Name, El N)]
      go _ [] = []
      go vs ((names, ty) : rest) = do
        let fieldTy = ty vs
        let fields = fmap (\x -> (x, reflect head (Proj recordType.level spine x) fieldTy ((`proj` x) <$> desc))) names
        fields ++ go (LSnocChunk vs (Vector.fromList (map snd fields))) rest
  fromList (go recordType.capture (toList recordType.fieldTypes))

reflect :: Head -> Spine -> Ty N -> Maybe (Evaluation El D) -> El N
reflect head spine ~ty edesc = do
  let k desc = do
        let ~expansion = case behavior ty of
              LikeRecord recordType ->
                IntoCons (expandRecord recordType head spine desc)
              _ -> NotApplicable
        Neu $ Neutral head spine ty expansion desc
  case edesc of
    Just (Describe desc) -> k (Just desc)
    Just (Become v) -> v
    Just (BecomeWith f) -> f (BareNeutral head spine)
    Nothing -> k Nothing

local :: FId -> Ty N -> El N
local i a = reflect (LocalVar i) Id a Nothing

data DecodedNeutral = DecodedNeutral
  { head :: Head
  , spine :: Spine
  , universe :: Universe
  , description :: ~(Maybe (Ty D))
  }

data BareNeutral = BareNeutral
  { head :: Head
  , spine :: Spine
  }

class ToBare n where
  toBare :: n -> BareNeutral

instance ToBare Neutral where
  toBare n = BareNeutral n.head n.spine

instance ToBare DecodedNeutral where
  toBare n = BareNeutral n.head n.spine

-- Elements
--------------------------------------------------------------------------------

data InitNeutral = InitNeutral
  { name :: BareNeutral
  , initialOf :: Ty N
  , spine :: Spine
  , expansion :: ~Expansion
  }

expandInitRecord :: RecordType -> BareNeutral -> Spine -> Dict (El N)
expandInitRecord recordType head spine = do
  let go :: Locals -> [([Name], Locals -> Ty N)] -> [(Name, El N)]
      go _ [] = []
      go vs ((names, ty) : rest) = do
        let fieldTy = ty vs
        let fields = fmap (\x -> (x, reflectInit head (Proj recordType.level spine x) fieldTy)) names
        fields ++ go (LSnocChunk vs (Vector.fromList (map snd fields))) rest
  fromList (go recordType.capture (toList recordType.fieldTypes))

reflectInit :: BareNeutral -> Spine -> Ty N -> El N
reflectInit bn spine ty = do
  let ~expansion = case behavior ty of
        LikeRecord recordType ->
          IntoCons (expandInitRecord recordType bn spine)
        _ -> NotApplicable
  InitNeu $ InitNeutral bn ty spine expansion

fullNeu :: InitNeutral -> BareNeutral
fullNeu n = BareNeutral n.name.head (composeSpines n.name.spine n.spine)

data El :: Case -> Type where
  Neu :: Neutral -> El N
  InitNeu :: InitNeutral -> El N
  Code :: Universe -> Ty c -> El c
  Lam :: FunctionVariant -> ~(Ty N) -> Clo El c -> El c
  Cons :: Level -> Dict (Evaluation El c) -> El c
  Lit :: Literal -> El N

app :: FunctionVariant -> El c -> El N -> Evaluation El c
app _ (Lam _ _ clo) arg = appClo clo arg
app fv (Neu n) arg =
  reflect n.head (App fv n.spine arg) (appTy n.ty arg) ((flip (app fv) arg) <$> n.description)
app fv (InitNeu n) arg =
  reflectInit n.name (App fv n.spine arg) (appTy n.initialOf arg)
app _ _ _ = panic "ill-typed application"

coerceToFields :: El c -> Dict (Evaluation El c)
coerceToFields (Cons _ fields) = fields
coerceToFields (Neu n) = case n.expansion of
  IntoCons fields -> fields
  _ -> panic "unexpanded neutral of record type"
coerceToFields (InitNeu n) = case n.expansion of
  IntoCons fields -> fields
  _ -> panic "unexpanded init neutral of record type"
coerceToFields _ = panic "ill-typed projection"

proj :: El c -> Name -> Evaluation El c
proj v x = elemAt (coerceToFields v) x

-- Types
--------------------------------------------------------------------------------

data FunctionType = FunctionType
  { variant :: FunctionVariant
  , dom :: Ty N
  , cod :: MultiClo Ty N
  }

data RecordType = RecordType
  { level :: Level
  , capture :: Locals
  , fieldTypes :: MultiDict (Locals -> Ty N)
  }

data InductiveType = InductiveType
  { initialOf :: Ty N
  , spine :: Spine
  }

data EqualityType = EqualityType
  { at :: Ty N
  , lhs :: El N
  , rhs :: El N
  }

typeForProjection :: RecordType -> Name -> Dict (El N) -> Ty N
typeForProjection rt x fields = go rt.capture (toList rt.fieldTypes) fields.values
 where
  -- The type of a multi-field sees all preceding multi-fields but
  -- none of its own.
  go _ [] _ = panic "field not in record type"
  go locals ((xs, fieldTy) : rest) remaining
    | x `elem` xs = fieldTy locals
    | otherwise =
        let (group, remaining') = Vector.splitAt (length xs) remaining
         in go (LSnocChunk locals group) rest remaining'

data Ty :: Case -> Type where
  U :: Universe -> Ty N
  Decode :: DecodedNeutral -> Ty N
  InitDecode :: InitNeutral -> Ty N
  Function :: FunctionType -> Ty N
  Record :: RecordType -> Ty D
  Eq :: EqualityType -> Ty N
  BuiltinTy :: BuiltinTy -> Ty N

instance DebugVal (Ty c) where
  debugVal = \case
    U _ -> "U"
    Decode _ -> "Decode"
    InitDecode _ -> "InitDecode"
    Function _ -> "Function"
    Record _ -> "Record"
    Eq _ -> "Eq"
    BuiltinTy _ -> "BuiltinTy"

instance LevelOf (Ty c) where
  levelOf = \case
    U u -> codesInto u
    Decode n -> decodesInto n.universe
    Function ft -> levelOf ft.variant
    Record rt -> rt.level
    InitDecode _ -> Level Set HSet
    Eq ety -> Level (levelOf ety.at).mlevel (equalityHLevelOf (levelOf ety.at).hlevel)
    BuiltinTy _ -> Level Set HSet -- Only Int/String so far

behavior :: Ty c -> TypeBehavior
behavior = \case
  U u -> LikeU u
  Decode n -> case n.description of
    Just t -> behavior t
    Nothing -> NoRules
  InitDecode n -> LikeInductive n
  Function ft -> LikeFunction ft
  Record rt -> LikeRecord rt
  Eq _ -> NoRules
  BuiltinTy bty -> LikeBuiltinTy bty

decode :: (HasEvaluation c) => El c -> Evaluation Ty c
decode (Code _ a) = epure a
decode (Neu n) = do
  let u = case behavior n.ty of
        LikeU u' -> u'
        b -> panic $ "decoding a neutral of non-universe type: " ++ debugVal b
  let k desc = Decode (DecodedNeutral n.head n.spine u desc)
  case decode <$> n.description of
    Just (Describe desc) -> k (Just desc)
    Just (Become ty) -> ty
    Just (BecomeWith f) -> f (BareNeutral n.head n.spine)
    Nothing -> k Nothing
decode (InitNeu n) = InitDecode n
decode _ = panic "ill-typed decoding"

-- Type behavior
--------------------------------------------------------------------------------

data TypeBehavior
  = LikeU Universe
  | LikeFunction FunctionType
  | LikeRecord RecordType
  | LikeInductive InitNeutral
  | LikeBuiltinTy BuiltinTy
  | NoRules

instance DebugVal TypeBehavior where
  debugVal = \case
    LikeU _ -> "LikeU"
    LikeFunction _ -> "LikeFunction"
    LikeRecord _ -> "LikeRecord"
    LikeInductive _ -> "LikeInductive"
    LikeBuiltinTy _ -> "LikeBuiltinTy"
    NoRules -> "NoRules"

appFunctionType :: FunctionType -> El N -> Ty N
appFunctionType ft arg = case ft.cod of
  MultiClo (binding : rest) locals body ->
    let locals' = case binding of
          Named _ -> LSnoc locals arg
          Anonymous -> locals
     in case rest of
          [] -> body locals'
          _ -> Function (ft{cod = MultiClo rest locals' body})
  MultiClo [] _ _ -> panic "function type with no bindings"

appTy :: Ty N -> El N -> Ty N
appTy (behavior -> LikeFunction ft) arg = appFunctionType ft arg
appTy a _ = panic $ "ill-typed computation of type for application: " ++ debugVal a

projTy :: Ty N -> El N -> Name -> Ty N
projTy (behavior -> LikeRecord rt) v x =
  typeForProjection rt x (coerceToFields v)
projTy _ _ _ = panic "ill-typed computation of type for projection"
